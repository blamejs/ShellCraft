use std::collections::HashSet;

use craft_project_id::{AbsPath, PathError, PathStyle, RelPath, StoredPath};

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
fn ordinary_windows_names_drop_trailing_dots_and_spaces() {
    let root = windows(r"C:\work\app");
    let file = windows(r"C:\work\app\src\main.rs");
    for text in [r"C:\work\app.", r"C:\work\app. ."] {
        let alias = windows(text);
        assert_eq!(alias, root, "{text}");
        assert_eq!(StoredPath::record(&alias, &file), StoredPath::InProject(RelPath::parse("src/main.rs").unwrap()));
    }
    assert_eq!(windows(r"C:\work. \...\ \app. ."), root);
    assert_eq!(windows(r"\\srv. \share. .\app."), windows(r"\\srv\share\app"));
    assert_eq!(windows("//srv. /share. ./app. "), windows(r"\\srv\share\app"));
    assert_eq!(root.resolve(r"src. \...\ \main.rs. .").unwrap(), file);
    assert_eq!(root.resolve(r"\work. \app. .").unwrap(), root);
    assert_eq!(root.resolve(r".\src\..\..").unwrap(), windows(r"C:\work"));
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
    for name in ["a:b", "con", "Com1.txt", "lpt9", "COM¹.txt", "lpt²", "trailing.", "trailing ", "q?", "t\u{1}"] {
        let rel = RelPath::parse(name).unwrap();
        assert!(posix_root.join(&rel).is_ok(), "{name:?}");
        assert!(matches!(windows_root.join(&rel), Err(PathError::NotRepresentable(_))), "{name:?}");
    }
    for name in ["com0", "com10", "com⁴", "console", "nul-free", "a.b"] {
        assert!(windows_root.join(&RelPath::parse(name).unwrap()).is_ok(), "{name:?}");
    }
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
    ] {
        let path = AbsPath::parse(text, style).unwrap();
        assert_eq!(AbsPath::parse(&path.to_string(), style).unwrap(), path, "{text}");
    }
}
