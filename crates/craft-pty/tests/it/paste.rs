use craft_pty::paste::{CANON_CHUNK, chunk_len};

#[test]
fn input_that_fits_is_one_piece() {
    assert_eq!(chunk_len(b"", 8), 0);
    assert_eq!(chunk_len(b"ls -l\n", 8), 6);
    assert_eq!(chunk_len(b"12345678", 8), 8);
}

#[test]
fn a_long_paste_ends_after_its_last_line_feed_within_the_limit() {
    let paste = b"one\ntwo\nthree\nfour\n";
    assert_eq!(chunk_len(paste, 10), 8);
    assert_eq!(&paste[..chunk_len(paste, 10)], b"one\ntwo\n");
}

#[test]
fn a_carriage_return_is_a_line_boundary() {
    assert_eq!(chunk_len(b"ab\rcdefgh", 6), 3);
}

#[test]
fn a_line_longer_than_the_limit_is_cut_at_the_limit() {
    let paste = vec![b'x'; CANON_CHUNK * 3];
    assert_eq!(chunk_len(&paste, CANON_CHUNK), CANON_CHUNK);
}

#[test]
fn a_cut_without_a_line_boundary_does_not_split_a_character() {
    // "aaaaaé" with é (two bytes) straddling the limit of 6.
    let paste = "aaaaaé and more".as_bytes();
    assert_eq!(chunk_len(paste, 6), 5);
    // A four-byte character that starts 3 bytes before the limit.
    let paste = "abc😀def".as_bytes();
    assert_eq!(chunk_len(paste, 4), 3);
    assert_eq!(chunk_len(paste, 7), 7);
}

#[test]
fn bytes_that_are_not_utf8_are_cut_at_the_limit() {
    let paste = [0x80u8; 20];
    assert_eq!(chunk_len(&paste, 8), 8);
}

#[test]
fn every_piece_of_a_long_paste_is_within_the_limit_and_the_pieces_add_up() {
    let mut paste = Vec::new();
    for i in 0..400 {
        paste.extend_from_slice(format!("line {i} {}\n", "y".repeat(i % 97)).as_bytes());
    }
    let mut rest = paste.as_slice();
    let mut total = 0;
    while !rest.is_empty() {
        let n = chunk_len(rest, CANON_CHUNK);
        assert!(n > 0 && n <= CANON_CHUNK);
        // Every line here is shorter than the limit, so every piece ends a line.
        assert_eq!(rest[n - 1], b'\n');
        total += n;
        rest = &rest[n..];
    }
    assert_eq!(total, paste.len());
}
