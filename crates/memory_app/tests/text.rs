#![allow(clippy::unwrap_used)]

use memory_app::{
    inline::split_code,
    search::{marks, words},
};

#[test]
fn code_loses_its_backticks_and_a_lonely_one_stays() {
    let (shown, code) = split_code("Run `mise run queue`, not the ` key.");

    assert_eq!(shown, "Run mise run queue, not the ` key.");
    assert_eq!(code.len(), 1);
    assert_eq!(&shown[code[0].clone()], "mise run queue");
}

#[test]
fn only_the_start_of_a_word_is_marked_also_beyond_ascii() {
    let text = "Export port 4100 to the PORTAL in Ålesund.";

    let marked: Vec<_> = marks(&words("port ål"), text)
        .into_iter()
        .map(|place| &text[place])
        .collect();

    assert_eq!(marked, ["port", "PORT", "Ål"]);
}
