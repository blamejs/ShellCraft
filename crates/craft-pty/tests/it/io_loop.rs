use std::time::Duration;

use craft_pty::paste::{CANON_CHUNK, CANON_LINE_MAX, chunk_len};
use craft_pty::{Output, TermMode};
use rustix::process::{Pid, Signal, WaitOptions, kill_process, waitpid};

use crate::support::{contains, read_to_close, read_until, sh};

#[test]
fn a_turn_with_nothing_to_do_returns_at_its_timeout() {
    let (mut lp, mut child) = sh("read x");
    let mut buf = [0u8; 64];
    for _ in 0..4 {
        let t = lp.turn(&mut buf, Some(Duration::ZERO)).unwrap();
        assert_eq!(t.output, Output::None);
        assert_eq!(t.written, 0);
    }
    child.kill().unwrap();
    read_to_close(&mut lp);
    child.wait().unwrap();
}

#[test]
fn a_wake_from_another_thread_is_delivered_without_pty_activity() {
    let (mut lp, mut child) = sh("read x");
    let waker = lp.waker();
    std::thread::spawn(move || waker.wake().unwrap()).join().unwrap();
    let mut buf = [0u8; 64];
    let turn = lp.turn(&mut buf, Some(Duration::ZERO)).unwrap();
    child.kill().unwrap();
    read_to_close(&mut lp);
    child.wait().unwrap();
    assert!(turn.woken, "the terminal wait did not report the cross-thread wake");
}

#[test]
fn a_closed_loop_returns_even_with_an_unconsumed_wake() {
    let (mut lp, mut child) = sh("exit 0");
    read_to_close(&mut lp);
    assert!(child.wait().unwrap().success());
    lp.waker().wake().unwrap();
    let turn = lp.turn(&mut [], None).unwrap();
    assert_eq!(turn.output, Output::None);
    assert_eq!(turn.written, 0);
    assert!(!turn.woken);
}

#[test]
fn the_loop_tracks_echo_and_canonical_mode() {
    let (mut lp, mut child) = sh("echo start; read a; stty -echo; echo hidden; read b; stty raw; echo raw; read c");
    read_until(&mut lp, b"start");
    assert_eq!(lp.mode(), TermMode { echo: true, canonical: true });
    lp.input().try_push(b"\n").unwrap();
    read_until(&mut lp, b"hidden");
    assert_eq!(lp.mode(), TermMode { echo: false, canonical: true });
    assert!(lp.mode().hides_input());
    lp.input().try_push(b"\n").unwrap();
    read_until(&mut lp, b"raw");
    assert!(!lp.mode().canonical);
    assert!(!lp.mode().hides_input());
    lp.input().try_push(b"\n").unwrap();
    child.kill().unwrap();
    read_to_close(&mut lp);
    child.wait().unwrap();
}

fn lines(count: usize, len: usize) -> Vec<u8> {
    let mut paste = Vec::new();
    for i in 0..count {
        let head = format!("{i:05} ");
        paste.extend_from_slice(head.as_bytes());
        paste.extend(std::iter::repeat_n(b'p', len - head.len() - 1));
        paste.push(b'\n');
    }
    paste
}

#[test]
fn in_canonical_mode_a_paste_keeps_every_byte_through_short_writes() {
    let (mut lp, mut child) = sh("stty -echo; echo ready; exec cat");
    read_until(&mut lp, b"ready");
    let paste = lines(40, 100);
    lp.input().try_push(&paste).unwrap();
    let mut buf = [0u8; 4096];
    let mut out = Vec::new();
    let mut offset = 0;
    let last = &paste[paste.len() - 100..paste.len() - 1];
    while !contains(&out, last) {
        let t = lp.turn(&mut buf, None).unwrap();
        assert!(!t.line_overflow);
        if t.written > 0 {
            let offered = chunk_len(&paste[offset..], CANON_CHUNK);
            assert_eq!(paste[offset + offered - 1], b'\n');
            // The kernel may accept only a prefix of the chunk offered to it.
            assert!(t.written <= offered, "wrote {} bytes from {offered} offered", t.written);
            offset += t.written;
        }
        match t.output {
            Output::Data(n) => out.extend_from_slice(&buf[..n]),
            Output::Closed => panic!("cat closed the terminal"),
            Output::None => {}
        }
    }
    assert_eq!(offset, paste.len());
    let echoed: Vec<u8> = out.iter().copied().filter(|&b| b != b'\r').collect();
    assert!(contains(&echoed, &paste));
    child.kill().unwrap();
    read_to_close(&mut lp);
    child.wait().unwrap();
}

#[test]
fn a_line_longer_than_the_canonical_line_buffer_is_reported() {
    let (mut lp, mut child) = sh("stty -echo; echo ready; exec cat");
    read_until(&mut lp, b"ready");
    let mut paste = vec![b'x'; CANON_LINE_MAX + 100];
    paste.push(b'\n');
    lp.input().try_push(&paste).unwrap();
    assert!(write_all(&mut lp));
    child.kill().unwrap();
    read_to_close(&mut lp);
    child.wait().unwrap();
}

/// Runs turns until the input is written and returns whether any turn reported a line overflow.
fn write_all(lp: &mut craft_pty::PtyLoop) -> bool {
    let mut buf = [0u8; 4096];
    let mut overflow = false;
    while !lp.input().is_empty() {
        let t = lp.turn(&mut buf, None).unwrap();
        assert_ne!(t.output, Output::Closed);
        overflow |= t.line_overflow;
    }
    overflow
}

#[test]
fn a_line_that_passes_the_limit_in_the_piece_that_ends_it_is_reported() {
    let (mut lp, mut child) = sh("stty -echo; echo ready; exec cat");
    read_until(&mut lp, b"ready");
    // The first part of the line stays under the limit.
    lp.input().try_push(&vec![b'x'; CANON_LINE_MAX - 100]).unwrap();
    assert!(!write_all(&mut lp));
    // The rest passes it, in a piece that also ends the line.
    let mut rest = vec![b'x'; 200];
    rest.extend_from_slice(b"\nshort\n");
    lp.input().try_push(&rest).unwrap();
    assert!(write_all(&mut lp));
    // The next line starts from zero.
    lp.input().try_push(b"another short line\n").unwrap();
    assert!(!write_all(&mut lp));
    child.kill().unwrap();
    read_to_close(&mut lp);
    child.wait().unwrap();
}

/// Waits for the shell's stop handshake, so the next stage starts only when the test allows it.
fn wait_stopped(child: &craft_pty::Child) -> Pid {
    let pid = Pid::from_raw(child.pid() as i32).unwrap();
    let (_, status) = waitpid(Some(pid), WaitOptions::UNTRACED).unwrap().unwrap();
    assert!(status.stopped());
    pid
}

#[test]
fn a_canonical_switch_without_reading_output_chunks_and_tracks_the_next_line() {
    let (mut lp, mut child) = sh("stty raw -echo; echo ready; dd bs=1 count=1 >/dev/null 2>/dev/null; kill -STOP $$; \
         stty -raw -echo icanon; echo canonical; kill -STOP $$; read y");
    assert!(contains(&read_until(&mut lp, b"ready\n"), b"ready\n"));
    assert!(!lp.mode().canonical);
    lp.pause_output(true);
    lp.input().try_push(b"x").unwrap();
    assert!(!write_all(&mut lp));
    // The shell cannot switch modes until the raw write and its turn have finished.
    kill_process(wait_stopped(&child), Signal::CONT).unwrap();
    // The next stop confirms the switch and marker happened without a loop read.
    wait_stopped(&child);
    let mut buf = [0u8; 4096];
    loop {
        let t = lp.turn(&mut buf, None).unwrap();
        assert_eq!(t.output, Output::None);
        if t.output_waiting {
            break;
        }
    }
    assert!(!lp.mode().canonical);
    let mut line = vec![b'x'; CANON_LINE_MAX + 100];
    line.push(b'\n');
    lp.input().try_push(&line).unwrap();
    let mut largest = 0;
    let mut overflow = false;
    while !lp.input().is_empty() {
        let t = lp.turn(&mut buf, None).unwrap();
        assert_eq!(t.output, Output::None);
        largest = largest.max(t.written);
        overflow |= t.line_overflow;
    }
    child.kill().unwrap();
    lp.pause_output(false);
    read_to_close(&mut lp);
    child.wait().unwrap();
    assert!(largest <= CANON_CHUNK, "the largest write was {largest} bytes");
    assert!(overflow);
}

#[test]
fn reading_raw_mode_clears_a_partial_canonical_line_before_canonical_mode_returns() {
    let partial = CANON_LINE_MAX - 100;
    let (mut lp, mut child) = sh(&format!(
        "stty -echo; echo ready; kill -STOP $$; stty raw -echo min 1 time 0; \
         dd bs=1 count={partial} >/dev/null 2>/dev/null; echo raw; kill -STOP $$; \
         stty -raw -echo icanon; echo canonical; read y; exec cat"
    ));
    assert!(contains(&read_until(&mut lp, b"ready\r\n"), b"ready\r\n"));
    lp.input().try_push(&vec![b'x'; partial]).unwrap();
    assert!(!write_all(&mut lp));
    kill_process(wait_stopped(&child), Signal::CONT).unwrap();
    assert!(contains(&read_until(&mut lp, b"raw\n"), b"raw\n"));
    assert!(!lp.mode().canonical);
    // No input is written between observing raw mode and observing canonical mode again.
    kill_process(wait_stopped(&child), Signal::CONT).unwrap();
    assert!(contains(&read_until(&mut lp, b"canonical\r\n"), b"canonical\r\n"));
    assert!(lp.mode().canonical);
    let mut line = vec![b'y'; 200];
    line.push(b'\n');
    lp.input().try_push(&line).unwrap();
    let overflow = write_all(&mut lp);
    child.kill().unwrap();
    read_to_close(&mut lp);
    child.wait().unwrap();
    assert!(!overflow);
}

#[test]
fn kill_and_erase_characters_keep_the_line_short() {
    let (mut lp, mut child) = sh("stty -echo erase '^?' kill '^U'; echo ready; exec cat");
    read_until(&mut lp, b"ready");
    // Short lines, each thrown away with the kill character (Ctrl+U), add up to twice the limit.
    let mut killed = Vec::new();
    while killed.len() < 2 * CANON_LINE_MAX {
        killed.extend_from_slice(&[b'k'; 300]);
        killed.push(0x15);
    }
    lp.input().try_push(&killed).unwrap();
    assert!(!write_all(&mut lp));
    // A line just under the limit, with 20 bytes erased (DEL) and 20 typed again.
    let mut erased = vec![b'e'; CANON_LINE_MAX - 10];
    erased.extend_from_slice(&[0x7f; 20]);
    erased.extend_from_slice(&[b'e'; 20]);
    erased.push(b'\n');
    lp.input().try_push(&erased).unwrap();
    assert!(!write_all(&mut lp));
    child.kill().unwrap();
    read_to_close(&mut lp);
    child.wait().unwrap();
}

#[test]
fn eol2_without_iexten_keeps_the_line_in_progress() {
    let (mut lp, mut child) = sh("stty -echo -iexten eol2 '^B'; echo ready; exec cat");
    read_until(&mut lp, b"ready\r\n");
    let mut line = Vec::new();
    while line.len() <= CANON_LINE_MAX {
        line.extend_from_slice(&[b'x'; 100]);
        line.push(0x02);
    }
    line.push(b'\n');
    lp.input().try_push(&line).unwrap();
    let overflow = write_all(&mut lp);
    child.kill().unwrap();
    read_to_close(&mut lp);
    child.wait().unwrap();
    assert!(overflow);
}

#[test]
fn flow_control_characters_do_not_join_the_line() {
    let (mut lp, mut child) = sh("stty -echo ixon start '^Q' stop '^S'; echo ready; exec cat");
    read_until(&mut lp, b"ready\r\n");
    let mut line = vec![b'x'; CANON_LINE_MAX - 10];
    for _ in 0..50 {
        // Resume output immediately after each STOP.
        line.extend_from_slice(&[0x13, 0x11]);
    }
    line.push(b'\n');
    lp.input().try_push(&line).unwrap();
    let overflow = write_all(&mut lp);
    child.kill().unwrap();
    read_to_close(&mut lp);
    child.wait().unwrap();
    assert!(!overflow);
}

#[test]
fn erase_after_an_overflow_shortens_the_line_from_the_limit() {
    let (mut lp, mut child) = sh("stty -echo erase '^?'; echo ready; exec cat");
    read_until(&mut lp, b"ready\r\n");
    lp.input().try_push(&vec![b'x'; CANON_LINE_MAX + 500]).unwrap();
    let first_overflow = write_all(&mut lp);
    let mut rest = vec![0x7f; 20];
    rest.extend_from_slice(&[b'x'; 10]);
    rest.push(b'\n');
    lp.input().try_push(&rest).unwrap();
    let second_overflow = write_all(&mut lp);
    child.kill().unwrap();
    read_to_close(&mut lp);
    child.wait().unwrap();
    assert!(first_overflow);
    assert!(!second_overflow);
}

#[test]
fn signal_characters_with_noflsh_keep_the_line_in_progress() {
    noflsh_preserves_input("stty -echo noflsh intr '^C'; trap '' INT; echo ready; exec cat", 0x03);
}

#[test]
fn carriage_return_interrupts_with_noflsh_keep_the_line_in_progress() {
    noflsh_preserves_input("stty -echo noflsh icrnl intr '^M'; trap '' INT; echo ready; exec cat", b'\r');
}

fn noflsh_preserves_input(script: &str, signal: u8) {
    let (mut lp, mut child) = sh(script);
    read_until(&mut lp, b"ready\r\n");
    // Linux reserves room for the line delimiter. Darwin can drop it when the line fills
    // its input queue, so exercise the interrupt there with a line that fits.
    let fills_kernel_buffer = cfg!(any(target_os = "linux", target_os = "android"));
    let pieces = if fills_kernel_buffer { (2 * CANON_LINE_MAX).div_ceil(300) } else { 2 };
    let mut line = Vec::new();
    for _ in 0..pieces {
        line.extend_from_slice(&[b's'; 300]);
        line.push(signal);
    }
    lp.input().try_push(&line).unwrap();
    let overflow = write_all(&mut lp);
    lp.input().try_push(b"\n").unwrap();
    let out = read_until(&mut lp, b"\n");
    child.kill().unwrap();
    read_to_close(&mut lp);
    child.wait().unwrap();
    let retained = if fills_kernel_buffer { CANON_LINE_MAX - 1 } else { pieces * 300 };
    assert_eq!(out, [vec![b's'; retained], b"\r\n".to_vec()].concat());
    assert_eq!(overflow, fills_kernel_buffer);
}

#[test]
fn stripped_kill_characters_keep_the_line_short() {
    let (mut lp, mut child) = sh("stty -echo istrip kill '^U'; echo ready; exec cat");
    read_until(&mut lp, b"ready\r\n");
    let mut killed = Vec::new();
    while killed.len() < 2 * CANON_LINE_MAX {
        killed.extend_from_slice(&[b'k'; 300]);
        killed.push(0x95);
    }
    lp.input().try_push(&killed).unwrap();
    let overflow = write_all(&mut lp);
    lp.input().try_push(b"short\n").unwrap();
    let out = read_until(&mut lp, b"\n");
    child.kill().unwrap();
    read_to_close(&mut lp);
    child.wait().unwrap();
    assert!(!overflow);
    assert_eq!(out, b"short\r\n");
}

#[test]
fn carriage_returns_without_input_mapping_keep_the_line_in_progress() {
    let (mut lp, mut child) = sh("stty -echo -icrnl -igncr -inlcr; echo ready; exec cat");
    read_until(&mut lp, b"ready");
    let mut line = Vec::new();
    while line.len() <= CANON_LINE_MAX {
        line.extend_from_slice(&[b'x'; 100]);
        line.push(b'\r');
    }
    line.push(b'\n');
    lp.input().try_push(&line).unwrap();
    assert!(write_all(&mut lp));
    child.kill().unwrap();
    read_to_close(&mut lp);
    child.wait().unwrap();
}

#[test]
fn ignored_carriage_returns_do_not_count_toward_the_line() {
    let (mut lp, mut child) = sh("stty -echo igncr icrnl -inlcr; echo ready; exec cat");
    read_until(&mut lp, b"ready");
    let mut line = vec![b'\r'; CANON_LINE_MAX + 100];
    line.extend_from_slice(b"short\n");
    lp.input().try_push(&line).unwrap();
    assert!(!write_all(&mut lp));
    child.kill().unwrap();
    read_to_close(&mut lp);
    child.wait().unwrap();
}

#[test]
fn mapped_line_feeds_do_not_map_back_to_line_endings() {
    let (mut lp, mut child) = sh("stty -echo -igncr icrnl inlcr; echo ready; exec cat");
    read_until(&mut lp, b"ready");
    let mut line = Vec::new();
    while line.len() <= CANON_LINE_MAX {
        line.extend_from_slice(&[b'x'; 100]);
        line.push(b'\n');
    }
    // A received CR maps to NL and ends the line; received NL maps only to CR.
    line.push(b'\r');
    lp.input().try_push(&line).unwrap();
    assert!(write_all(&mut lp));
    lp.input().try_push(b"short\r").unwrap();
    assert!(!write_all(&mut lp));
    child.kill().unwrap();
    read_to_close(&mut lp);
    child.wait().unwrap();
}

#[test]
fn output_written_before_the_program_ended_is_read_after_more_input_is_queued() {
    let (mut lp, mut child) = sh("stty -echo; echo ready; read x; echo goodbye");
    assert!(contains(&read_until(&mut lp, b"ready\r\n"), b"ready"));
    // With output paused, the loop writes the line the program waits for and reads nothing.
    lp.pause_output(true);
    lp.input().try_push(b"\n").unwrap();
    let mut buf = [0u8; 256];
    while !lp.input().is_empty() {
        assert_eq!(lp.turn(&mut buf, None).unwrap().output, Output::None);
    }
    // Wait for final output without reading it. A terminal can drain its output before allowing
    // the program to close, so collect the exit status only after reading the output.
    while !lp.turn(&mut buf, None).unwrap().output_waiting {}
    lp.input().try_push(b"late input\n").unwrap();
    lp.pause_output(false);
    let out = read_to_close(&mut lp);
    assert!(contains(&out, b"goodbye"), "{}", String::from_utf8_lossy(&out));
    assert!(child.wait().unwrap().success());
}

#[test]
fn an_empty_buffer_reads_nothing_and_keeps_the_session() {
    let (mut lp, mut child) = sh("echo one; read x");
    let mut empty = [0u8; 0];
    // Turns with an empty buffer go on until the master has reported output; none is read and
    // the session stays open.
    loop {
        let t = lp.turn(&mut empty, None).unwrap();
        assert_eq!(t.output, Output::None);
        assert!(!lp.is_closed());
        if t.output_waiting {
            break;
        }
    }
    assert_eq!(lp.pty().read(&mut empty).unwrap_err().kind(), std::io::ErrorKind::InvalidInput);
    let out = read_until(&mut lp, b"one");
    assert!(contains(&out, b"one"));
    child.kill().unwrap();
    read_to_close(&mut lp);
    child.wait().unwrap();
}

#[test]
fn in_raw_mode_a_paste_is_not_cut_into_canonical_pieces() {
    let (mut lp, mut child) = sh("stty raw -echo; echo ready; exec cat");
    read_until(&mut lp, b"ready");
    let paste = vec![b'r'; 3000];
    lp.input().try_push(&paste).unwrap();
    let mut buf = [0u8; 4096];
    let mut written = 0;
    let mut largest = 0;
    let mut read = 0;
    while read < paste.len() {
        let t = lp.turn(&mut buf, None).unwrap();
        assert!(!t.line_overflow);
        written += t.written;
        largest = largest.max(t.written);
        if let Output::Data(n) = t.output {
            read += buf[..n].iter().filter(|&&b| b == b'r').count();
        }
    }
    assert_eq!(written, paste.len());
    assert!(largest > CANON_CHUNK, "the largest write was {largest} bytes");
    child.kill().unwrap();
    read_to_close(&mut lp);
    child.wait().unwrap();
}

#[test]
fn a_program_that_does_not_read_leaves_input_queued_and_the_loop_free() {
    let (mut lp, mut child) = sh("stty raw -echo; echo ready; exec sleep 600");
    read_until(&mut lp, b"ready");
    let mut lp = {
        // Swap in a loop with a large buffer around the same terminal.
        let pty = lp.into_pty();
        craft_pty::PtyLoop::new(pty, 1 << 20).unwrap()
    };
    let paste = vec![b'q'; 1 << 20];
    assert_eq!(lp.input().push_partial(&paste), paste.len());
    let mut buf = [0u8; 256];
    // The kernel may move data between its PTY buffers after a zero-write turn, so two adjacent
    // polls need not agree. Check that a bounded turn runs out of room after making progress.
    let mut saturated = false;
    for _ in 0..64 {
        let turn = lp.turn(&mut buf, Some(Duration::from_millis(10))).unwrap();
        if turn.written == 0 && !lp.input().is_empty() && lp.input().len() < paste.len() {
            saturated = true;
            break;
        }
    }
    child.kill().unwrap();
    read_to_close(&mut lp);
    child.wait().unwrap();
    assert!(saturated, "a non-reading child should leave part of the paste queued");
}

#[test]
fn paused_output_is_read_once_resumed() {
    let (mut lp, mut child) = sh("echo one; read x; echo two; read y");
    read_until(&mut lp, b"one");
    lp.pause_output(true);
    lp.input().try_push(b"\n").unwrap();
    let mut buf = [0u8; 256];
    // Turns go on until the input is written and the master has reported output; none of it is
    // read while output is paused.
    loop {
        let t = lp.turn(&mut buf, None).unwrap();
        assert_eq!(t.output, Output::None);
        if lp.input().is_empty() && t.output_waiting {
            break;
        }
    }
    lp.pause_output(false);
    let out = read_until(&mut lp, b"two");
    assert!(contains(&out, b"two"));
    child.kill().unwrap();
    read_to_close(&mut lp);
    child.wait().unwrap();
}

#[test]
fn the_end_of_the_session_is_reported_once() {
    let (mut lp, mut child) = sh("echo bye");
    let out = read_to_close(&mut lp);
    assert!(contains(&out, b"bye"));
    assert!(child.wait().unwrap().success());
    let mut buf = [0u8; 64];
    assert_eq!(lp.turn(&mut buf, Some(Duration::ZERO)).unwrap().output, Output::None);
    assert!(lp.is_closed());
}
