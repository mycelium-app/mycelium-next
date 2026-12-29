use std::error::Error;

use runtime_protocol::mcp::Secret;
use url::Url;

const HIDDEN: &str = "[hidden]";
const SHORTEST_HIDDEN: usize = 4;
/// Shorter parts of a path, such as `mcp`, are words and not keys.
const SHORTEST_KEY_IN_PATH: usize = 8;

/// What went wrong, with each cause, for a person or an agent to read.
pub fn describe(error: &dyn Error) -> String {
    let mut text = error.to_string();
    let mut source = error.source();
    while let Some(cause) = source {
        let cause_text = cause.to_string();
        if !text.contains(&cause_text) {
            text.push_str(": ");
            text.push_str(&cause_text);
        }

        source = cause.source();
    }

    text
}

/// Leaves nothing of `address` in `text` but the scheme, host and port. Its path
/// and query can hold a key, which a server may also repeat on its own.
pub fn hide_address(text: &str, address: &Url) -> String {
    let origin = address.origin().ascii_serialization();
    let segments = address.path_segments().into_iter().flatten();
    let mut keys: Vec<Secret> = segments
        .filter(|segment| segment.len() >= SHORTEST_KEY_IN_PATH)
        .map(Secret::new)
        .collect();
    let query = address.query().unwrap_or_default();
    keys.push(Secret::new(query));
    for pair in query.split('&') {
        let (_, value) = pair.split_once('=').unwrap_or_default();
        keys.push(Secret::new(value));
    }

    let mut parts = text.split(&origin);
    let mut shown = hide(parts.next().unwrap_or_default(), &keys);
    for part in parts {
        let end = part.find(char::is_whitespace).unwrap_or(part.len());
        let (rest, after) = part.split_at(end);
        let kept = rest.trim_end_matches([')', ':', ',', '.', '"']);
        shown.push_str(&origin);
        if !kept.is_empty() {
            shown.push('/');
            shown.push_str(HIDDEN);
        }

        shown.push_str(&rest[kept.len()..]);
        shown.push_str(&hide(after, &keys));
    }

    shown
}

/// Replaces every one of `secrets` in `text`.
pub fn hide<'a>(text: &str, secrets: impl IntoIterator<Item = &'a Secret>) -> String {
    let mut values: Vec<&str> = secrets
        .into_iter()
        .map(Secret::expose)
        .filter(|value| value.len() >= SHORTEST_HIDDEN)
        .collect();
    values.sort_by_key(|value| std::cmp::Reverse(value.len()));
    values
        .into_iter()
        .fold(text.to_owned(), |text, value| text.replace(value, HIDDEN))
}

#[cfg(test)]
#[allow(clippy::unwrap_used)]
mod tests {
    use super::*;

    #[test]
    fn only_the_host_of_an_address_is_shown() {
        let address = "https://mcp.example.com/made-up-key)1/mcp?team=made-up-team";
        let address = Url::parse(address).unwrap();
        let text = format!(
            "error for url ({address}): no answer from \
             https://mcp.example.com/.well-known/made-up-key)1/mcp, \
             Cannot POST /made-up-key)1/mcp for made-up-team at https://mcp.example.com."
        );

        assert_eq!(
            hide_address(&text, &address),
            "error for url (https://mcp.example.com/[hidden]): no answer from \
             https://mcp.example.com/[hidden], \
             Cannot POST /[hidden]/mcp for [hidden] at https://mcp.example.com."
        );
    }
}
