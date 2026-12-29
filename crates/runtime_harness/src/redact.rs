/// Hides whatever could be a key or token in words an agent or its program wrote
/// about a failure, because they are logged.
pub(crate) fn without_secrets(text: &str) -> String {
    let is_part = |it: char| it.is_ascii_alphanumeric() || matches!(it, '-' | '_' | '+' | '=');
    let mut safe = String::with_capacity(text.len());
    let mut rest = text;
    while !rest.is_empty() {
        let end = rest.find(|it| !is_part(it)).unwrap_or(rest.len());
        let (word, after) = rest.split_at(end);
        safe.push_str(if may_be_secret(word) {
            "[hidden]"
        } else {
            word
        });
        let next = after.find(is_part).unwrap_or(after.len());
        safe.push_str(&after[..next]);
        rest = &after[next..];
    }

    safe
}

fn may_be_secret(word: &str) -> bool {
    word.len() >= 20
        && word.contains(|it: char| it.is_ascii_digit())
        && word.contains(|it: char| it.is_ascii_alphabetic())
}

#[cfg(test)]
mod tests {
    use super::without_secrets;

    #[test]
    fn keys_are_hidden_and_the_rest_stays_readable() {
        assert_eq!(
            without_secrets(
                "KEY='sk-test-0123456789abcdef' refused by /usr/lib/node_modules/x.js:12"
            ),
            "KEY='[hidden]' refused by /usr/lib/node_modules/x.js:12"
        );
        assert_eq!(
            without_secrets("env: node: not found"),
            "env: node: not found"
        );
    }
}
