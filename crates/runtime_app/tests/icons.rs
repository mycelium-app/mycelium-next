#![allow(clippy::unwrap_used)]

use runtime_app::icons::{SERVER, from_paths};

fn drawn(paths: &[&str]) -> Vec<u8> {
    let paths: Vec<String> = paths.iter().map(|path| (*path).to_owned()).collect();
    from_paths(&paths)
}

#[test]
fn a_picture_is_drawn_from_its_paths() {
    let drawn = String::from_utf8(drawn(&["M4 4h16v16H4z", "m9 1.5,2-3"])).unwrap();
    assert!(drawn.contains(r#"viewBox="0 0 24 24""#));
    assert!(drawn.contains(r#"stroke="currentColor""#));
    assert!(drawn.contains(r#"<path d="M4 4h16v16H4z"/><path d="m9 1.5,2-3"/></svg>"#));
}

#[test]
fn anything_but_a_path_gives_the_plain_picture() {
    let markup = r#"M4 4"/><image href="https://example.com/a.png"/><path d=""#;
    for path in [markup, "M4 4&#34;", "url(https://example.com)", "", "4 4"] {
        assert_eq!(drawn(&["M4 4h16", path]), SERVER, "{path}");
    }

    assert_eq!(drawn(&[]), SERVER);
}

#[test]
fn a_picture_has_at_most_16_paths_and_2000_characters() {
    let half = format!("M{}", "1".repeat(999));
    assert_ne!(drawn(&[&half, &half]), SERVER);
    assert_eq!(drawn(&[&half, &half, "M4 4"]), SERVER);
    assert_ne!(drawn(&["M4 4"; 16]), SERVER);
    assert_eq!(drawn(&["M4 4"; 17]), SERVER);
}
