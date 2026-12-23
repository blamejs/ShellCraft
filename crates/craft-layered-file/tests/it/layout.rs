use craft_layered_file::{ComposeError, DamageKind, LocalEdit, MAX_FILE_BYTES, Scope, compose, local_edit, read_file};

use crate::{device, hash, md};

#[test]
fn a_shared_base_file_reads_back_as_the_base_and_the_devices_section() {
    let (m, d) = (md(), device("d1"));
    for (base, section) in [("# Rules\nbe brief\n", "use tabs\n"), ("no final break", "none here"), ("", ""), ("a\r\nb\r\n", "c\r\n")] {
        let file = compose(Scope::SharedBase, base, section, &d, &m).unwrap();
        let parts = read_file(Scope::SharedBase, &file, &d, &m).unwrap();
        assert!(parts.before.starts_with(base) && parts.section.as_deref().unwrap().starts_with(section), "{file:?}");
        assert!(parts.after.is_empty());
        assert_eq!(local_edit(Scope::SharedBase, base, section, &file, &d, &m).unwrap(), LocalEdit::None, "{file:?}");
    }
}

#[test]
fn a_byte_order_mark_in_front_of_the_markers_is_kept() {
    let (d, bom) = (device("d1"), "\u{feff}");
    for m in [md(), hash()] {
        let plain = compose(Scope::SharedBase, "", "sec\n", &d, &m).unwrap();
        let file = format!("{bom}{plain}");
        let parts = read_file(Scope::SharedBase, &file, &d, &m).unwrap();
        assert_eq!((parts.before.as_str(), parts.section.as_deref(), parts.after.as_str()), (bom, Some("sec\n"), ""));
        assert_eq!(compose(Scope::SharedBase, bom, "sec\n", &d, &m).unwrap(), file);
        assert_eq!(local_edit(Scope::SharedBase, bom, "sec\n", &file, &d, &m).unwrap(), LocalEdit::None);
        let LocalEdit::Outside(parts) = local_edit(Scope::SharedBase, "", "sec\n", &file, &d, &m).unwrap() else {
            panic!("an added mark is an edit")
        };
        assert_eq!(parts.into_base(), (bom.to_owned(), "sec\n".to_owned()));
        // A marker behind a byte order mark is still refused in a text.
        assert!(matches!(compose(Scope::Synced, &file, "", &d, &m), Err(ComposeError::MarkerInBase(ref e)) if e.line == 1));
    }
}

#[test]
fn markers_follow_the_line_breaks_of_the_text() {
    let file = compose(Scope::SharedBase, "a\r\n", "b", &device("d1"), &hash()).unwrap();
    assert!(!file.replace("\r\n", "").contains('\n'), "{file:?}");
}

#[test]
fn scopes_without_sections_write_the_text_and_refuse_a_section() {
    let (m, d) = (md(), device("d1"));
    for scope in [Scope::MachineSpecific, Scope::Synced] {
        assert_eq!(compose(scope, "text\n", "", &d, &m).unwrap(), "text\n");
        assert_eq!(compose(scope, "text\n", "more", &d, &m), Err(ComposeError::SectionOutsideSharedBase));
    }
}

#[test]
fn a_base_or_section_holding_a_marker_line_is_refused() {
    let (m, d) = (md(), device("d1"));
    let marker = m.begin(&device("d2"));
    let in_base = compose(Scope::SharedBase, &format!("a\n{marker}\n"), "", &d, &m);
    assert!(matches!(in_base, Err(ComposeError::MarkerInBase(ref e)) if e.line == 2));
    let in_section = compose(Scope::SharedBase, "a\n", &format!("{marker}\n"), &d, &m);
    assert!(matches!(in_section, Err(ComposeError::MarkerInSection(ref e)) if e.line == 1));
    assert!(matches!(compose(Scope::Synced, &marker, "", &d, &m), Err(ComposeError::MarkerInBase(_))));
}

#[test]
fn an_indented_hash_line_in_the_marker_shape_stays_in_the_text() {
    let (h, d) = (hash(), device("d1"));
    let (base, section) = (format!("  {}\n*.log\n", h.begin(&d)), format!("\t{}\n", h.end(&d)));
    let file = compose(Scope::SharedBase, &base, &section, &d, &h).unwrap();
    let parts = read_file(Scope::SharedBase, &file, &d, &h).unwrap();
    assert_eq!((parts.before.as_str(), parts.section.as_deref(), parts.after.as_str()), (base.as_str(), Some(section.as_str()), ""));
    // A file without sections holds such a line too.
    assert_eq!(compose(Scope::Synced, &base, "", &d, &h).unwrap(), base);
    assert_eq!(read_file(Scope::Synced, &base, &d, &h).unwrap().before, base);
}

#[test]
fn hash_markers_indented_by_hand_are_damage() {
    let (h, d) = (hash(), device("d1"));
    let (b, e) = (h.begin(&d), h.end(&d));
    let cases = [
        // One marker of the pair leaves the other without its pair.
        (format!("base\n  {b}\nmine\n{e}\n"), DamageKind::EndWithoutBegin, 4),
        (format!("base\n{b}\nmine\n\t{e}\n"), DamageKind::BeginWithoutEnd, 2),
        // With both indented, the section would read as part of the base.
        (format!("base\n  {b}\nmine\n  {e}\n"), DamageKind::Indented, 2),
        ("\u{feff}\t# app:v2 machine d1 begin\nmine\n".to_owned(), DamageKind::Indented, 1),
        ("base\n  #app:v1 machine d1 begin\nmine\n".to_owned(), DamageKind::Indented, 2),
    ];
    for (file, kind, line) in cases {
        let err = read_file(Scope::SharedBase, &file, &d, &h).unwrap_err();
        assert_eq!((err.kind, err.line), (kind, line), "{file:?}");
    }
    // Another indented `#` line does not stop the read.
    let file = "  # apple: a pattern\n";
    assert_eq!(read_file(Scope::SharedBase, file, &d, &h).unwrap().before, file);
}

#[test]
fn a_file_larger_than_the_limit_is_not_composed() {
    let big = "x".repeat(MAX_FILE_BYTES);
    assert_eq!(compose(Scope::SharedBase, &big, "", &device("d1"), &md()), Err(ComposeError::TooLarge));
}

#[test]
fn damaged_markers_stop_the_read() {
    let (m, d, other) = (md(), device("d1"), device("d2"));
    let (b, e) = (m.begin(&d), m.end(&d));
    let cases = [
        (format!("x\n{}\n", m.begin(&other)), DamageKind::OtherDevice(other.clone()), 2),
        (format!("{b}\n{e}\n{b}\n{e}\n"), DamageKind::Repeated, 3),
        (format!("{b}\n{b}\n{e}\n"), DamageKind::Repeated, 2),
        (format!("{e}\n"), DamageKind::EndWithoutBegin, 1),
        (format!("a\n{b}\nb\n"), DamageKind::BeginWithoutEnd, 2),
        ("<!-- app:v3 machine d1 begin -->\n".to_owned(), DamageKind::UnknownVersion, 1),
        ("<!-- app:v1 machine d1 start -->\n".to_owned(), DamageKind::Unreadable, 1),
    ];
    for (file, kind, line) in cases {
        let err = read_file(Scope::SharedBase, &file, &d, &m).unwrap_err();
        assert_eq!((err.kind, err.line), (kind, line), "{file:?}");
    }
    let err = read_file(Scope::MachineSpecific, &format!("a\n{b}\n"), &d, &m).unwrap_err();
    assert_eq!(err.kind, DamageKind::MarkerOutsideSharedBase);
}

#[test]
fn an_edit_inside_the_section_is_a_new_section_and_one_outside_is_the_users_choice() {
    let (m, d) = (md(), device("d1"));
    let (base, section) = ("base\n", "mine\n");
    let file = compose(Scope::SharedBase, base, section, &d, &m).unwrap();

    let edited = file.replace("mine\n", "mine\nmore\n");
    assert_eq!(local_edit(Scope::SharedBase, base, section, &edited, &d, &m).unwrap(), LocalEdit::Section("mine\nmore\n".into()));

    let added = format!("base\nadded\n{}", file.strip_prefix("base\n").unwrap());
    let LocalEdit::Outside(parts) = local_edit(Scope::SharedBase, base, section, &added, &d, &m).unwrap() else { panic!("not outside") };
    assert_eq!(parts.clone().into_section(base), Some(("base\n".into(), "added\nmine\n".into())));
    assert_eq!(parts.into_base(), ("base\nadded\n".into(), "mine\n".into()));

    let changed_base = file.replace("base\n", "changed\n");
    let LocalEdit::Outside(parts) = local_edit(Scope::SharedBase, base, section, &changed_base, &d, &m).unwrap() else { panic!("not outside") };
    assert_eq!(parts.into_section(base), None);

    let after = format!("{file}tail\n");
    assert!(matches!(local_edit(Scope::SharedBase, base, section, &after, &d, &m).unwrap(), LocalEdit::Outside(_)));

    assert_eq!(local_edit(Scope::Synced, "a\n", "", "b\n", &d, &m).unwrap(), LocalEdit::Whole("b\n".into()));
}

#[test]
fn an_edit_given_to_the_section_leaves_a_byte_order_mark_in_the_base() {
    let (m, d) = (md(), device("d1"));
    let file = format!("\u{feff}{}", compose(Scope::SharedBase, "", "sec\n", &d, &m).unwrap());
    let LocalEdit::Outside(parts) = local_edit(Scope::SharedBase, "", "sec\n", &file, &d, &m).unwrap() else { panic!("an added mark is an edit") };
    let (base, section) = parts.into_section("").unwrap();
    assert_eq!((base.as_str(), section.as_str()), ("\u{feff}", "sec\n"));
    assert_eq!(compose(Scope::SharedBase, &base, &section, &d, &m).unwrap(), file);

    // A mark the file no longer has leaves the base without one.
    let file = compose(Scope::SharedBase, "base\n", "sec\n", &d, &m).unwrap();
    let LocalEdit::Outside(parts) = local_edit(Scope::SharedBase, "\u{feff}base\n", "sec\n", &file, &d, &m).unwrap() else {
        panic!("a removed mark is an edit")
    };
    assert_eq!(parts.into_section("\u{feff}base\n"), Some(("base\n".into(), "sec\n".into())));
}
