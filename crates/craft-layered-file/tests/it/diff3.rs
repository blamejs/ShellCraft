//! The three-way diff test set: each case is an ancestor, two sides, and the merge expected.

use craft_layered_file::{DiffError, Hunk, MAX_DIFF_LINES, diff3, merge};

/// The text of one side read back from the hunks.
pub fn side(hunks: &[Hunk<'_>], mine: bool) -> String {
    hunks
        .iter()
        .map(|h| {
            let (m, t) = match *h {
                Hunk::Same(s) => (s, s),
                Hunk::Mine { ancestor, mine } => (mine, ancestor),
                Hunk::Theirs { ancestor, theirs } => (ancestor, theirs),
                Hunk::Both { text, .. } => (text, text),
                Hunk::Conflict { mine, theirs, .. } => (mine, theirs),
                _ => ("", ""),
            };
            if mine { m } else { t }
        })
        .collect()
}

pub fn ancestor(hunks: &[Hunk<'_>]) -> String {
    hunks
        .iter()
        .map(|h| match *h {
            Hunk::Same(s) => s,
            Hunk::Mine { ancestor, .. } | Hunk::Theirs { ancestor, .. } | Hunk::Both { ancestor, .. } | Hunk::Conflict { ancestor, .. } => ancestor,
            _ => "",
        })
        .collect()
}

/// (ancestor, mine, theirs, merged text, conflicts)
const CASES: &[(&str, &str, &str, &str, usize)] = &[
    // Nothing changed.
    ("a\nb\n", "a\nb\n", "a\nb\n", "a\nb\n", 0),
    // One side changed.
    ("a\nb\nc\n", "a\nB\nc\n", "a\nb\nc\n", "a\nB\nc\n", 0),
    ("a\nb\nc\n", "a\nb\nc\n", "a\nb\nC\n", "a\nb\nC\n", 0),
    // Both sides changed different lines.
    ("a\nb\nc\nd\ne\n", "A\nb\nc\nd\ne\n", "a\nb\nc\nd\nE\n", "A\nb\nc\nd\nE\n", 0),
    // Both sides made the same change.
    ("a\nb\nc\n", "a\nX\nc\n", "a\nX\nc\n", "a\nX\nc\n", 0),
    // Both sides changed the same line differently.
    ("a\nb\nc\n", "a\nM\nc\n", "a\nT\nc\n", "a\n<<<<<<< mine\nM\n=======\nT\n>>>>>>> theirs\nc\n", 1),
    // Both sides added different lines at the same place.
    ("a\n", "a\nm\n", "a\nt\n", "a\n<<<<<<< mine\nm\n=======\nt\n>>>>>>> theirs\n", 1),
    // Changes that touch in the ancestor are one conflict.
    ("a\nb\nc\n", "a\nB\nc\n", "a\nb\nC\n", "a\n<<<<<<< mine\nB\nc\n=======\nb\nC\n>>>>>>> theirs\n", 1),
    // A deletion on one side and an edit elsewhere on the other.
    ("a\nb\nc\nd\n", "a\nc\nd\n", "a\nb\nc\nD\n", "a\nc\nD\n", 0),
    // A deletion and an edit of the same line conflict.
    ("a\nb\nc\n", "a\nc\n", "a\nB\nc\n", "a\n<<<<<<< mine\n=======\nB\n>>>>>>> theirs\nc\n", 1),
    // Empty texts.
    ("", "", "", "", 0),
    ("", "m\n", "", "m\n", 0),
    ("", "m\n", "t\n", "<<<<<<< mine\nm\n=======\nt\n>>>>>>> theirs\n", 1),
    // The file deleted on one side: every line removed.
    ("a\nb\n", "", "a\nb\n", "", 0),
    // A last line without a line break.
    ("a\nx\nb", "a\nx\nb\n", "A\nx\nb", "A\nx\nb\n", 0),
    ("a\nb", "a\nm", "a\nt", "a\n<<<<<<< mine\nm\n=======\nt\n>>>>>>> theirs\n", 1),
    // Two conflicts apart.
    (
        "a\nb\nc\nd\ne\n",
        "M\nb\nc\nd\nm\n",
        "T\nb\nc\nd\nt\n",
        "<<<<<<< mine\nM\n=======\nT\n>>>>>>> theirs\nb\nc\nd\n<<<<<<< mine\nm\n=======\nt\n>>>>>>> theirs\n",
        2,
    ),
];

#[test]
fn the_merge_of_each_case_is_the_one_expected() {
    for &(a, m, t, merged, conflicts) in CASES {
        let out = merge(a, m, t).unwrap();
        assert_eq!((out.text.as_str(), out.conflicts), (merged, conflicts), "ancestor {a:?}, mine {m:?}, theirs {t:?}");
    }
}

#[test]
fn the_hunks_give_back_each_text() {
    for &(a, m, t, _, _) in CASES {
        let hunks = diff3(a, m, t).unwrap();
        assert_eq!((ancestor(&hunks), side(&hunks, true), side(&hunks, false)), (a.to_owned(), m.to_owned(), t.to_owned()));
    }
}

#[test]
fn a_merge_keeps_the_line_breaks_of_the_texts() {
    let out = merge("a\r\nb\r\n", "a\r\nM\r\n", "a\r\nT\r\n").unwrap();
    assert!(!out.text.replace("\r\n", "").contains('\n'), "{:?}", out.text);
}

#[test]
fn a_crlf_outside_the_conflict_controls_the_marker_lines() {
    let out = merge("start\nold\nsame\nend\n", "start\nmine\nsame\nend\r\n", "start\ntheirs\nsame\nend\n").unwrap();
    assert_eq!(out.conflicts, 1);
    assert_eq!(out.text, "start\n<<<<<<< mine\r\nmine\n=======\r\ntheirs\n>>>>>>> theirs\r\nsame\nend\r\n");
}
#[test]
fn texts_with_more_lines_than_the_limit_are_not_diffed() {
    let long = "x\n".repeat(MAX_DIFF_LINES + 1);
    assert_eq!(diff3("", &long, "").unwrap_err(), DiffError::TooManyLines);
    assert!(diff3("", &"x\n".repeat(MAX_DIFF_LINES), "").is_ok());
}
