#![no_main]

use libfuzzer_sys::fuzz_target;

// The first byte picks the line limit and the cap, the second the size of the reads, and the rest
// is the program's output.
fuzz_target!(|data: &[u8]| {
    if let Err(broken) = craft_process::fuzzing::check_lines(data) {
        panic!("{broken}");
    }
});
