/// The name of a model without its maker in front, if the name itself starts
/// with the maker: "DeepSeek: DeepSeek V4.1 Flash" is "DeepSeek V4.1 Flash".
/// Any other name stays as it is. Search the full name, not this one.
pub fn short_model_name(name: &str) -> &str {
    let Some((maker, rest)) = name.split_once(": ") else {
        return name;
    };
    let Some((start, end)) = rest.split_at_checked(maker.len()) else {
        return name;
    };
    let is_whole_word = !end.starts_with(char::is_alphanumeric);
    if !maker.is_empty() && start.eq_ignore_ascii_case(maker) && is_whole_word {
        return rest;
    }

    name
}
