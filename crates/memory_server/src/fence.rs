/// Text that somebody else wrote, between tags that it can neither close nor open.
pub fn block(tag: &str, attributes: &[(&str, Option<String>)], text: &str) -> String {
    let attributes = attributes.iter().filter_map(|(name, value)| {
        let value = value.as_ref()?.replace('"', "'").replace('<', "\u{2039}");
        Some(format!(" {name}=\"{value}\""))
    });
    let attributes: String = attributes.collect();
    let mut text = text.to_owned();
    for mark in [format!("<{tag}"), format!("</{tag}")] {
        let lowercase = text.to_ascii_lowercase();
        let found: Vec<usize> = lowercase.match_indices(&mark).map(|(at, _)| at).collect();
        for at in found.into_iter().rev() {
            text.insert(at + 1, '\\');
        }
    }

    format!("<{tag}{attributes}>\n{text}\n</{tag}>")
}
