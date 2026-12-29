//! Time per call of the crate's operations, printed as microseconds per call.
//!
//! Run with `cargo bench -p craft-layered-file`.

use std::hint::black_box;
use std::time::Instant;

use craft_layered_file::{CommentSyntax, ContentHash, DeviceId, Markers, Scope, compose, diff3, local_edit, merge, read_file};

fn bench(name: &str, iterations: u32, mut f: impl FnMut()) {
    for _ in 0..iterations / 10 {
        f();
    }
    let start = Instant::now();
    for _ in 0..iterations {
        f();
    }
    let per_call = start.elapsed().as_secs_f64() * 1e6 / f64::from(iterations);
    println!("{name:<56} {per_call:>12.2} us/call");
}

/// About `bytes` of rules text in lines of about 64 bytes.
fn rules(bytes: usize, seed: u32) -> String {
    let mut out = String::with_capacity(bytes + 80);
    let mut n = seed;
    while out.len() < bytes {
        n = n.wrapping_mul(1_103_515_245).wrapping_add(12_345);
        out.push_str(&format!("- rule {n:010}: keep the change narrow and name the file it touches\n"));
    }
    out
}

fn main() {
    let (Ok(markers), Ok(device)) = (Markers::new("app", CommentSyntax::Html), DeviceId::parse("dev-1")) else { return };
    let base = rules(60 * 1024, 1);
    let section = rules(4 * 1024, 2);
    let Ok(file) = compose(Scope::SharedBase, &base, &section, &device, &markers) else { return };

    bench("compose, 64 KiB shared base and section", 2_000, || {
        let _ = black_box(compose(Scope::SharedBase, black_box(&base), black_box(&section), &device, &markers));
    });
    bench("compose and hash, 64 KiB", 2_000, || {
        if let Ok(text) = compose(Scope::SharedBase, black_box(&base), black_box(&section), &device, &markers) {
            black_box(ContentHash::of(text.as_bytes()));
        }
    });
    bench("hash, 64 KiB", 2_000, || {
        black_box(ContentHash::of(black_box(file.as_bytes())));
    });
    bench("read_file, 64 KiB", 2_000, || {
        let _ = black_box(read_file(Scope::SharedBase, black_box(&file), &device, &markers));
    });
    bench("local_edit, 64 KiB, unchanged", 2_000, || {
        let _ = black_box(local_edit(Scope::SharedBase, &base, &section, black_box(&file), &device, &markers));
    });

    let mut mine = base.clone();
    mine.insert_str(base.len() / 3, "- a line added on this device\n");
    let mut theirs = base.clone();
    theirs.push_str("- a line added on another device\n");
    bench("diff3, 64 KiB, one change on each side", 200, || {
        let _ = black_box(diff3(black_box(&base), black_box(&mine), black_box(&theirs)));
    });
    bench("merge, 64 KiB, one change on each side", 200, || {
        let _ = black_box(merge(black_box(&base), black_box(&mine), black_box(&theirs)));
    });

    // A complete rewrite at the line limit, with no shared lines.
    let a = "a\n".repeat(10_000);
    let m = "m\n".repeat(10_000);
    let t = "t\n".repeat(10_000);
    bench("diff3, 10,000 lines, every line changed on both sides", 5, || {
        let _ = black_box(diff3(black_box(&a), black_box(&m), black_box(&t)));
    });

    // A short shared header is kept outside the replaced body.
    let a = format!("header\n{}", "a\n".repeat(9_999));
    let m = format!("header\n{}", "m\n".repeat(9_999));
    let t = format!("header\n{}", "t\n".repeat(9_999));
    bench("diff3, 10,000 lines, only the header shared", 5, || {
        let _ = black_box(diff3(black_box(&a), black_box(&m), black_box(&t)));
    });

    // The unique common line stays between two replacements.
    let a = format!("{}common\n{}", "a\n".repeat(4_999), "a\n".repeat(5_000));
    let m = format!("{}common\n{}", "m\n".repeat(4_999), "m\n".repeat(5_000));
    let t = format!("{}common\n{}", "t\n".repeat(4_999), "t\n".repeat(5_000));
    bench("diff3, 10,000 lines, one shared interior line", 5, || {
        let _ = black_box(diff3(black_box(&a), black_box(&m), black_box(&t)));
    });

    let separated = |line: &str| format!("{}first\n{}second\n{}", line.repeat(3_333), line.repeat(3_332), line.repeat(3_333));
    let a = separated("a\n");
    let m = separated("m\n");
    let t = separated("t\n");
    bench("diff3, 10,000 lines, two shared interior lines", 5, || {
        let _ = black_box(diff3(black_box(&a), black_box(&m), black_box(&t)));
    });

    // Five common lines still exercise the general diff.
    let separated = |line: &str| {
        let body = line.repeat(1_666);
        format!("{body}first\n{body}second\n{body}third\n{body}fourth\n{body}fifth\n{}", line.repeat(1_665))
    };
    let a = separated("a\n");
    let m = separated("m\n");
    let t = separated("t\n");
    bench("diff3, 10,000 lines, five shared interior lines", 5, || {
        let _ = black_box(diff3(black_box(&a), black_box(&m), black_box(&t)));
    });
}
