use std::io::{self, Read, Write};
use std::path::PathBuf;
use std::thread::{self, JoinHandle};

use craft_pty::PtySize;
use craft_pty::windows::{CommandBuilder, ConPty, Pipes, available};

#[test]
fn invalid_dimensions_and_working_directories_are_refused() {
    let result = ConPty::spawn(CommandBuilder::new("unused"), PtySize::cells(0, 80));
    assert_eq!(result.err().unwrap().kind(), io::ErrorKind::InvalidInput);
    let result = ConPty::spawn(CommandBuilder::new("unused"), PtySize::cells(24, u16::MAX));
    assert_eq!(result.err().unwrap().kind(), io::ErrorKind::InvalidInput);

    let missing = std::env::temp_dir().join(format!("craft-pty-missing-dir-{}", std::process::id()));
    let mut command = CommandBuilder::new("cmd.exe");
    command.args(["/d", "/c", "exit", "0"]).current_dir(missing);
    let error = ConPty::spawn(command, PtySize::default()).err().unwrap();
    assert!(error.raw_os_error().is_some(), "{error}");
}

#[test]
fn a_bad_executable_reports_the_windows_startup_error() {
    let source_file = PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("Cargo.toml");
    let error = ConPty::spawn(CommandBuilder::new(source_file), PtySize::default()).err().unwrap();
    // ERROR_BAD_EXE_FORMAT: Windows found the file, but could not run it.
    assert_eq!(error.raw_os_error(), Some(193), "{error}");
}

#[test]
fn a_windows_console_reads_input_and_observes_the_new_size() {
    assert!(available());
    let powershell = PathBuf::from(std::env::var_os("SystemRoot").unwrap()).join("System32/WindowsPowerShell/v1.0/powershell.exe");
    let mut command = CommandBuilder::new(powershell);
    command.args([
        "-NoProfile",
        "-NonInteractive",
        "-Command",
        "$item = [Console]::ReadLine(); [Console]::WriteLine(('GOT={0};SIZE={1}x{2}' -f $item, [Console]::WindowWidth, [Console]::WindowHeight))",
    ]);
    let (mut terminal, Pipes { output, mut input }) = ConPty::spawn(command, PtySize::default()).unwrap();
    let reader = drain(output);
    assert_eq!(terminal.size(), PtySize::cells(24, 80));
    assert!(terminal.try_wait().unwrap().is_none());
    terminal.resize(PtySize::cells(33, 101)).unwrap();
    input.write_all(b"console-test\r").unwrap();
    let status = terminal.wait().unwrap();
    drop(input);
    drop(terminal);
    let bytes = reader.join().unwrap().unwrap();
    assert!(status.success());
    let expected = b"GOT=console-test;SIZE=101x33";
    assert!(bytes.windows(expected.len()).any(|part| part == expected), "{}", String::from_utf8_lossy(&bytes));
}

#[test]
fn the_childs_exit_code_is_preserved_after_wait() {
    let mut command = CommandBuilder::new("cmd");
    command.env("PATHEXT", ";;.EXE;").args(["/d", "/c", "exit", "259"]);
    let (mut terminal, Pipes { output, input }) = ConPty::spawn(command, PtySize::default()).unwrap();
    let reader = drain(output);
    let status = terminal.wait().unwrap();
    drop(input);
    assert_eq!(status.code(), 259);
    assert_eq!(terminal.try_wait().unwrap().unwrap().code(), 259);
    drop(terminal);
    reader.join().unwrap().unwrap();
}

#[test]
fn terminating_the_job_releases_the_output_worker() {
    let mut command = CommandBuilder::new("cmd.exe");
    command.args(["/d", "/q"]);
    let (mut terminal, Pipes { output, input }) = ConPty::spawn(command, PtySize::default()).unwrap();
    let reader = drain(output);
    assert!(terminal.try_wait().unwrap().is_none());
    terminal.kill().unwrap();
    let status = terminal.wait().unwrap();
    drop(input);
    drop(terminal);
    reader.join().unwrap().unwrap();
    assert!(!status.success());
}

fn drain(output: impl Read + Send + 'static) -> JoinHandle<io::Result<Vec<u8>>> {
    thread::spawn(move || {
        let mut captured = Vec::new();
        output.take(64 * 1024).read_to_end(&mut captured)?;
        Ok(captured)
    })
}
