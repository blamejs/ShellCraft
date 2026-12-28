use craft_pty::{Full, InputBuffer};

#[test]
fn try_push_takes_all_or_nothing() {
    let mut b = InputBuffer::new(8);
    assert_eq!(b.try_push(b"abcde"), Ok(()));
    assert_eq!(b.try_push(b"fghij"), Err(Full { free: 3 }));
    assert_eq!(b.len(), 5);
    assert_eq!(b.front(), b"abcde");
}

#[test]
fn push_partial_takes_what_fits() {
    let mut b = InputBuffer::new(8);
    assert_eq!(b.push_partial(b"0123456789"), 8);
    assert_eq!(b.free(), 0);
    assert_eq!(b.push_partial(b"x"), 0);
    assert_eq!(b.front(), b"01234567");
}

#[test]
fn queued_bytes_come_out_in_order_across_the_end_of_the_ring() {
    let mut b = InputBuffer::new(8);
    assert_eq!(b.try_push(b"abcdef"), Ok(()));
    b.consume(4);
    assert_eq!(b.try_push(b"ghijk"), Ok(()));
    let mut out = Vec::new();
    while !b.is_empty() {
        let front = b.front().to_vec();
        out.extend_from_slice(&front);
        b.consume(front.len());
    }
    assert_eq!(out, b"efghijk");
    assert_eq!(b.capacity(), 8);
}

#[test]
fn consume_past_the_end_and_clear_empty_the_buffer() {
    let mut b = InputBuffer::new(4);
    assert_eq!(b.try_push(b"ab"), Ok(()));
    b.consume(10);
    assert!(b.is_empty());
    assert_eq!(b.try_push(b"cd"), Ok(()));
    b.clear();
    assert_eq!(b.free(), 4);
    assert_eq!(b.front(), b"");
}

#[test]
fn a_zero_capacity_buffer_refuses_input() {
    let mut b = InputBuffer::new(0);
    assert_eq!(b.try_push(b""), Ok(()));
    assert_eq!(b.try_push(b"a"), Err(Full { free: 0 }));
    assert_eq!(b.push_partial(b"a"), 0);
}
