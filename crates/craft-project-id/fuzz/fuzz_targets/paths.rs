#![no_main]

use craft_project_id::{AbsPath, CommitId, DotGit, PathStyle, RelPath, locate};
use libfuzzer_sys::fuzz_target;

// Absolute and relative paths read back as themselves, a relative path joined to a root is
// relative to that root again, and the `.git` file reader never fails other than with an error.
// Commit ids read back from their displayed hexadecimal form for both text and raw byte input.
fuzz_target!(|data: &[u8]| {
    if let Ok(id) = CommitId::from_bytes(data) {
        assert_eq!(CommitId::parse_hex(&id.to_string()).ok(), Some(id));
    }
    // Any bytes reach the `.git` file and the `commondir` file, each without the other.
    if let Ok(root) = AbsPath::parse("/src/x", PathStyle::Posix) {
        let _ = locate(&root, DotGit::File(data), None);
        let _ = locate(&root, DotGit::Directory, Some(data));
    }
    let Ok(text) = std::str::from_utf8(data) else { return };
    if let Ok(id) = CommitId::parse_hex(text) {
        assert_eq!(CommitId::parse_hex(&id.to_string()).ok(), Some(id));
    }
    for style in [PathStyle::Posix, PathStyle::Windows] {
        if let Ok(path) = AbsPath::parse(text, style) {
            assert_eq!(AbsPath::parse(&path.to_string(), style).ok(), Some(path));
        }
    }
    if let Ok(rel) = RelPath::parse(text) {
        assert_eq!(RelPath::parse(&rel.to_string()).ok(), Some(rel.clone()));
        for (root, style) in [("/r", PathStyle::Posix), (r"C:\r", PathStyle::Windows)] {
            if let Ok(root) = AbsPath::parse(root, style)
                && let Ok(joined) = root.join(&rel)
            {
                assert_eq!(joined.relative_to(&root), Some(rel.clone()));
            }
        }
    }
    if let Ok(root) = AbsPath::parse("/src/x", PathStyle::Posix) {
        let _ = locate(&root, DotGit::File(data), Some(data));
    }
});
