use std::collections::HashSet;

use craft_project_id::{AbsPath, MAX_PATH_BYTES, PathError, PathStyle, RelPath, StoredPath};

#[cfg(test)]
fn posix(text: &str) -> AbsPath {
    AbsPath::parse(text, PathStyle::Posix).unwrap()
}

#[cfg(test)]
fn windows(text: &str) -> AbsPath {
    AbsPath::parse(text, PathStyle::Windows).unwrap()
}

#[test]
fn windows_spellings_of_one_folder_are_one_path() {
    let forms = [r"C:\Work\App", "c:/work/app", r"C:\work\APP\", r"\\?\C:\Work\App", r"C:\Work\.\Tmp\..\App", "C:/Work\\App"];
    let first = windows(forms[0]);
    let mut hashes = HashSet::new();
    for form in forms {
        let path = windows(form);
        assert_eq!(path, first, "{form}");
        hashes.insert(path);
    }
    assert_eq!(hashes.len(), 1);

    let share = windows(r"\\Server\Share\App");
    assert_eq!(share, windows("//server/SHARE/app"));
    assert_eq!(share, windows(r"\\?\UNC\server\share\app"));
    assert_ne!(share, first);
}

#[test]
fn windows_names_fold_letter_case_by_the_windows_uppercase_table() {
    // Pairs that name one file on Windows.
    let same = [("é", "É"), ("μ", "Μ"), ("σ", "Σ"), ("ǆ", "Ǆ"), ("ÿ", "Ÿ"), ("ⱥ", "Ⱥ"), ("ᾀ", "ᾈ"), ("ж", "Ж"), ("ă", "Ă"), ("ａ", "Ａ")];
    for (a, b) in same {
        let (low, up) = (windows(&format!(r"C:\f{a}")), windows(&format!(r"C:\f{b}")));
        assert_eq!(low, up, "{a} {b}");
        assert_eq!(HashSet::from([low, up]).len(), 1, "{a} {b}");
    }
    // Pairs that name two files: characters next to a run of letters, a letter whose uppercase
    // does not lead back to it, a pair Windows does not map, and letters outside the Basic
    // Multilingual Plane.
    let different = [("÷", "×"), ("ı", "I"), ("ſ", "S"), ("ς", "Σ"), ("ǅ", "ǆ"), ("ǅ", "Ǆ"), ("µ", "Μ"), ("ß", "ẞ"), ("ɪ", "Ɪ"), ("𐐨", "𐐀")];
    for (a, b) in different {
        let (one, other) = (windows(&format!(r"C:\f{a}")), windows(&format!(r"C:\f{b}")));
        assert_ne!(one, other, "{a} {b}");
        let file = windows(&format!(r"C:\f{b}\x"));
        assert!(!file.starts_with(&one), "{a} {b}");
        assert!(matches!(StoredPath::record(&one, &file), StoredPath::MachineSpecific(_)), "{a} {b}");
    }
}

#[test]
fn windows_trailing_dots_and_spaces_follow_full_path_rules() {
    let root = windows(r"C:\work\app");
    let file = windows(r"C:\work\app\src\main.rs");
    // The last name loses every trailing dot and space; `...` and ` ` at the end leave nothing.
    for text in [r"C:\work\app.", r"C:\work\app. .", r"C:\work\app..", r"C:\work\app\...", r"C:\work\app\ "] {
        let alias = windows(text);
        assert_eq!(alias, root, "{text}");
        assert_eq!(StoredPath::record(&alias, &file), StoredPath::InProject(RelPath::parse("src/main.rs").unwrap()));
    }
    // A name before a separator loses one dot that follows a character other than a dot.
    assert_eq!(windows(r"C:\work.\app"), root);
    assert_eq!(windows(r"C:\work\app.\"), root);
    assert_eq!(windows(r"C:\work\x.\..\app"), root);
    // Other names keep their dots and spaces.
    for (text, names) in [
        (r"C:\work..\app", ["work..", "app"]),
        (r"C:\work \app", ["work ", "app"]),
        (r"C:\work .\app", ["work ", "app"]),
        (r"C:\work. .\app", ["work. ", "app"]),
        (r"C:\work. \app", ["work. ", "app"]),
        (r"C:\work\..app", ["work", "..app"]),
    ] {
        let path = windows(text);
        assert_ne!(path, root, "{text}");
        assert_eq!(path.names().collect::<Vec<_>>(), names, "{text}");
    }
    assert_eq!(windows(r"C:\a\...\b").names().collect::<Vec<_>>(), ["a", "...", "b"]);
    assert_eq!(windows(r"C:\a\ \b").names().collect::<Vec<_>>(), ["a", " ", "b"]);
    // The trim applies to the last name left once `.` and `..` are resolved.
    assert_eq!(windows(r"C:\work\app..\src\.."), root);
    assert_eq!(windows(r"C:\work\app..\.").to_string(), r"C:\work\app");
    assert_eq!(windows(r"C:\work\app..\").to_string(), r"C:\work\app..\");
    // `.. ` is a name, and as the last name it is trimmed away rather than leading up.
    assert_eq!(windows(r"C:\work\app\x\.. ").to_string(), r"C:\work\app\x");
    // A folder whose name ends with a space is a different folder.
    assert!(matches!(StoredPath::record(&root, &windows(r"C:\work\app \x")), StoredPath::MachineSpecific(_)));
    let repo = windows(r"C:\repo");
    for text in [r"C:\repo\dir \file", r"C:\repo\dir..\file", r"C:\repo\con"] {
        let path = windows(text);
        let stored = StoredPath::record(&repo, &path);
        assert!(matches!(stored, StoredPath::MachineSpecific(_)), "{text}");
        assert_eq!(stored.resolve(&repo).unwrap(), path, "{text}");
    }
    // The server keeps its dots and spaces; the share loses them only when it ends the text.
    assert_eq!(windows(r"\\srv. \share. .\app.").to_string(), r"\\srv. \share. .\app");
    assert_eq!(windows(r"\\srv\share. ."), windows(r"\\srv\share"));
    assert_eq!(windows(r"\\srv\share.\x\.."), windows(r"\\srv\share"));
    assert_ne!(windows(r"\\srv\share.\x"), windows(r"\\srv\share\x"));
    assert_eq!(windows(r"\\srv\share.\").to_string(), r"\\srv\share.\");
    assert_eq!(AbsPath::parse(r"\\srv\...", PathStyle::Windows), Err(PathError::NotAbsolute));
    // Relative text resolves by the same rules.
    assert_eq!(root.resolve(r"src.\main.rs. .").unwrap(), file);
    assert_eq!(root.resolve(r"\work.\app. .").unwrap(), root);
    assert_eq!(root.resolve(r".\src\..\..").unwrap(), windows(r"C:\work"));
    assert_ne!(root.resolve(r"src \main.rs").unwrap(), file);
    assert_eq!(posix("/work/app.").to_string(), "/work/app.");
}

#[test]
fn posix_names_keep_their_case() {
    assert_ne!(posix("/work/App"), posix("/work/app"));
    assert_eq!(posix("/work//app/./src/.."), posix("/work/app"));
    assert_eq!(posix("/.."), posix("/"));
}

#[test]
fn paths_that_are_not_absolute_are_refused() {
    for text in ["work/app", r"C:\work"] {
        assert_eq!(AbsPath::parse(text, PathStyle::Posix), Err(PathError::NotAbsolute), "{text}");
    }
    for text in [r"work\app", r"\work\app", "C:work", "C:", r"\\server", r"\\server\"] {
        assert_eq!(AbsPath::parse(text, PathStyle::Windows), Err(PathError::NotAbsolute), "{text}");
    }
    // Verbatim names that change meaning once the `\\?\` prefix is gone are refused.
    for text in [
        r"\\.\COM1",
        r"\\?\Volume{0}\x",
        r"\\?\GLOBALROOT\Device",
        "//./pipe/x",
        r"\\?\C:",
        r"\\?\C:repo",
        r"\\?\C:\repo\notes.",
        r"\\?\C:\repo\..\x",
        r"\\?\C:\repo\con",
        r"\\?\UNC\srv\share\a/b",
        r"\\?\UNC\srv\share/a\b",
        r"\\?\UNC\srv\sh:are\a",
        r"\\?\UNC\sr:v\share\a",
        r"\\?\UNC\.\share\a",
        r"\\?\UNC\srv\..\a",
        r"\\?\UNC\srv.\share\a",
        r"\\?\UNC\srv\share \a",
        r"\\?\UNC\CON\share\a",
    ] {
        assert_eq!(AbsPath::parse(text, PathStyle::Windows), Err(PathError::Unsupported), "{text}");
    }
    assert_eq!(AbsPath::parse("", PathStyle::Posix), Err(PathError::Empty));
    assert_eq!(AbsPath::parse("/a\0b", PathStyle::Posix), Err(PathError::Nul));
}

#[test]
fn a_recorded_path_resolves_under_another_folder_of_the_project() {
    let root_here = posix("/home/dev/src/app");
    let file = posix("/home/dev/src/app/docs/guide.md");
    let stored = StoredPath::record(&root_here, &file);
    assert!(matches!(stored, StoredPath::InProject(_)));

    let root_there = windows(r"D:\code\app");
    let there = stored.resolve(&root_there).unwrap();
    assert_eq!(there, windows(r"d:\CODE\app\docs\guide.md"));
    assert!(there.starts_with(&root_there));

    // And back again, from the Windows side.
    let back = StoredPath::record(&root_there, &there);
    assert_eq!(back.resolve(&root_here).unwrap(), file);
}

#[test]
fn a_path_outside_the_project_is_kept_as_written() {
    let root = posix("/work/app");
    for outside in ["/work/application/x", "/work", "/etc/hosts"] {
        let stored = StoredPath::record(&root, &posix(outside));
        assert_eq!(stored, StoredPath::MachineSpecific(outside.to_owned()));
        assert_eq!(stored.resolve(&root).unwrap(), posix(outside));
    }
    // A POSIX name with a backslash cannot be written relative, so it stays as written too.
    let odd = posix(r"/work/app/a\b");
    assert!(matches!(StoredPath::record(&root, &odd), StoredPath::MachineSpecific(_)));
    // A path of the other style is refused, also when the Windows parser would read a share in it.
    for (text, other) in [("/etc/hosts", windows(r"C:\work")), (r"/\srv\share\x", windows(r"C:\work")), (r"\\srv\share\x", posix("/work"))] {
        assert_eq!(StoredPath::MachineSpecific(text.to_owned()).resolve(&other), Err(PathError::NotAbsolute), "{text}");
    }
    // A path on another drive is not under the root.
    assert!(!windows(r"D:\work\app\x").starts_with(&windows(r"C:\work\app")));
}

#[test]
fn relative_paths_stay_inside_their_folder() {
    assert_eq!(RelPath::parse("a/./b/../c").unwrap(), RelPath::parse("a/c").unwrap());
    assert!(RelPath::parse("a/..").unwrap().is_empty());
    assert_eq!(RelPath::parse("a/../..").unwrap_err(), PathError::Escapes);
    assert_eq!(RelPath::parse("/a").unwrap_err(), PathError::Absolute);
    assert_eq!(RelPath::parse(r"a\b").unwrap_err(), PathError::Backslash);
    for text in ["docs/guide.md", ".", "a b/c.d"] {
        let rel = RelPath::parse(text).unwrap();
        assert_eq!(RelPath::parse(&rel.to_string()).unwrap(), rel, "{text}");
    }
}

#[test]
fn names_windows_cannot_hold_are_refused_there_only() {
    let posix_root = posix("/work/app");
    let windows_root = windows(r"C:\work\app");
    for name in ["a:b", "con", "Com1.txt", "lpt9", "COM¹.txt", "lpt²", "trailing.", "trailing ", "q?", "t\u{1}", "t\u{1f}"] {
        let rel = RelPath::parse(name).unwrap();
        assert!(posix_root.join(&rel).is_ok(), "{name:?}");
        assert!(matches!(windows_root.join(&rel), Err(PathError::NotRepresentable(_))), "{name:?}");
    }
    // Windows refuses only the control characters U+0001 to U+001F in a name.
    for name in ["com0", "com10", "com⁴", "console", "nul-free", "a.b", "t\u{7f}", "t\u{85}", "t\u{9f}"] {
        assert!(windows_root.join(&RelPath::parse(name).unwrap()).is_ok(), "{name:?}");
    }
}

#[test]
fn a_recorded_path_at_the_length_limit_resolves_against_its_own_root() {
    // `ⱥ` and `Ⱥ` are one name on Windows, and `ⱥ` takes one more byte in UTF-8.
    let root = windows(r"C:\ⱥ");
    let head = r"C:\Ⱥ\";
    let path = windows(&format!("{head}{}", "a".repeat(MAX_PATH_BYTES - head.len())));
    assert!(path.starts_with(&root));
    let stored = StoredPath::record(&root, &path);
    assert!(stored.resolve(&root).is_ok_and(|back| back == path));
    // A root spelled the way the path spells it keeps the record relative.
    let same = windows(r"C:\Ⱥ");
    assert!(matches!(StoredPath::record(&same, &path), StoredPath::InProject(_)));
}

#[test]
fn display_reads_back_as_the_same_path() {
    for (text, style) in [
        ("/", PathStyle::Posix),
        ("/a/b", PathStyle::Posix),
        (r"C:\", PathStyle::Windows),
        (r"c:\a\b", PathStyle::Windows),
        (r"\\srv\share", PathStyle::Windows),
        (r"\\srv\share\a", PathStyle::Windows),
        (r"\\?\UNC\srv\share\a", PathStyle::Windows),
        (r"C:\a\b..\", PathStyle::Windows),
        (r"C:\a\b \", PathStyle::Windows),
        (r"C:\a\ ..\c", PathStyle::Windows),
        (r"\\srv\share.\", PathStyle::Windows),
        (r"\\srv. \share", PathStyle::Windows),
    ] {
        let path = AbsPath::parse(text, style).unwrap();
        assert_eq!(AbsPath::parse(&path.to_string(), style).unwrap(), path, "{text}");
    }
}

#[test]
fn joined_and_resolved_paths_stay_within_the_length_limit() {
    let long = "a".repeat(MAX_PATH_BYTES - 3);
    let rel = RelPath::parse(&long).unwrap();
    let root = posix("/r");
    // `/r/` and the name come to MAX_PATH_BYTES: accepted, and the text parses again.
    let joined = root.join(&rel).unwrap();
    assert_eq!(AbsPath::parse(&joined.to_string(), PathStyle::Posix).unwrap(), joined);
    assert_eq!(root.resolve(&long).unwrap(), joined);
    // One byte more is refused.
    let longer = format!("{long}b");
    assert_eq!(root.join(&RelPath::parse(&longer).unwrap()), Err(PathError::TooLong));
    assert_eq!(root.resolve(&longer), Err(PathError::TooLong));
    assert_eq!(windows(r"C:\r").resolve(&longer), Err(PathError::TooLong));
}
