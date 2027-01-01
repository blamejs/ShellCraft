//! Time per call of the crate's operations, printed as nanoseconds per call.
//!
//! Run with `cargo bench -p craft-project-id --bench identity`. Pass `-- --quick` for a short run.

use std::hint::black_box;
use std::time::Instant;

use craft_project_id::{
    AbsPath, CommitId, DotGit, Identity, PathStyle, RelPath, RootSet, StoredPath, WorktreeFiles, git_dir_path, locate, normalize_remote,
    worktree_link,
};

fn bench(name: &str, iterations: u32, mut f: impl FnMut()) {
    let iterations = if std::env::args_os().any(|arg| arg == "--quick") { (iterations / 20).max(1) } else { iterations };
    for _ in 0..iterations / 10 {
        f();
    }
    let start = Instant::now();
    for _ in 0..iterations {
        f();
    }
    let per_call = start.elapsed().as_nanos() as f64 / f64::from(iterations);
    println!("{name:<48} {per_call:>12.1} ns/call");
}

fn ids(range: std::ops::Range<u32>) -> RootSet {
    range
        .filter_map(|n| {
            let mut bytes = [0u8; 20];
            for (b, v) in bytes.iter_mut().zip(n.to_be_bytes().iter().cycle()) {
                *b = *v;
            }
            CommitId::from_bytes(&bytes).ok()
        })
        .collect()
}

fn main() {
    bench("normalize_remote https", 200_000, || {
        let _ = black_box(normalize_remote(black_box("https://user@Example.com:443/team/app.git")));
    });
    bench("normalize_remote scp", 200_000, || {
        let _ = black_box(normalize_remote(black_box("git@example.com:team/app.git")));
    });
    bench("normalize_remote ssh", 200_000, || {
        let _ = black_box(normalize_remote(black_box("ssh://git@example.com:2222/team/app.git")));
    });
    bench("normalize_remote ssh, escaped host", 200_000, || {
        let _ = black_box(normalize_remote(black_box("ssh://git@ex%61mple.com:2222/team/app.git")));
    });

    let a = ids(0..1_000);
    let b = ids(1_000..2_000);
    bench("RootSet::shares_root, 1,000 and 1,000, disjoint", 20_000, || {
        black_box(black_box(&a).shares_root(black_box(&b)));
    });

    let (Ok(url_a), Ok(url_b)) = (normalize_remote("https://example.com/team/app"), normalize_remote("git@example.com:someone/app")) else {
        return;
    };
    let one = Identity::new(Some(ids(0..4)), [url_a.clone(), url_b]);
    let two = Identity::new(Some(ids(3..6)), [url_a]);
    bench("Identity::compare, 4 roots and 2 remotes", 1_000_000, || {
        black_box(black_box(&one).compare(black_box(&two)));
    });

    bench("AbsPath::parse windows, 8 names", 200_000, || {
        let _ = black_box(AbsPath::parse(black_box(r"C:\Users\dev\src\app\crates\core\src\lib.rs"), PathStyle::Windows));
    });
    let (Ok(root), Ok(file)) =
        (AbsPath::parse("/home/dev/src/app", PathStyle::Posix), AbsPath::parse("/home/dev/src/app/crates/core/src/lib.rs", PathStyle::Posix))
    else {
        return;
    };
    bench("StoredPath::record, 4 names below the root", 200_000, || {
        black_box(StoredPath::record(black_box(&root), black_box(&file)));
    });
    let (Ok(rel), Ok(other_root)) = (RelPath::parse("crates/core/src/lib.rs"), AbsPath::parse(r"D:\code\app", PathStyle::Windows)) else {
        return;
    };
    bench("AbsPath::join onto a windows root", 200_000, || {
        let _ = black_box(black_box(&other_root).join(black_box(&rel)));
    });
    bench("locate, linked worktree", 200_000, || {
        if let Ok(git_dir) = git_dir_path(black_box(&root), DotGit::File(b"gitdir: /home/dev/src/main/.git/worktrees/x\n")) {
            let files = WorktreeFiles { commondir: Some(b"../..\n"), gitdir: Some(b"/home/dev/src/app/.git\n") };
            if let Ok(link) = worktree_link(&git_dir, files) {
                let _ = black_box(locate(black_box(&root), &git_dir, link.as_ref()));
            }
        }
    });
}
