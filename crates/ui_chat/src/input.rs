//! What an agent gives to a tool, as the person reads it who decides about the call. Nothing in
//! it is left out or hidden.

use std::fmt;

use serde::{
    Deserialize, Deserializer,
    de::{MapAccess, Visitor},
};
use serde_json::{Value, value::RawValue};

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Input {
    /// Names and values in their order. Empty for anything but an object.
    pub fields: Vec<(String, String)>,
    /// The JSON. Beside `fields` it is the text as it came.
    pub raw: String,
}

impl Input {
    pub(crate) fn of(input: &RawValue) -> Self {
        let fields =
            serde_json::from_str(input.get()).map_or_else(|_| Vec::new(), |Fields(all)| all);
        if fields.is_empty() {
            let value: Option<Value> = serde_json::from_str(input.get()).ok();
            let pretty = value.and_then(|value| serde_json::to_string_pretty(&value).ok());
            return Self {
                fields: Vec::new(),
                raw: json(pretty.as_deref().unwrap_or(input.get())),
            };
        }

        let fields = fields.into_iter();
        Self {
            fields: fields
                .map(|(key, value)| (name(&key), value_text(value)))
                .collect(),
            raw: json(input.get()),
        }
    }
}

/// An object as it came: with names that are there twice, and every digit of a number.
struct Fields<'a>(Vec<(String, &'a RawValue)>);

impl<'de> Deserialize<'de> for Fields<'de> {
    fn deserialize<D: Deserializer<'de>>(deserializer: D) -> Result<Self, D::Error> {
        struct Entries;

        impl<'de> Visitor<'de> for Entries {
            type Value = Fields<'de>;

            fn expecting(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
                formatter.write_str("an object")
            }

            fn visit_map<A: MapAccess<'de>>(self, mut map: A) -> Result<Self::Value, A::Error> {
                let mut all = Vec::new();
                while let Some(entry) = map.next_entry()? {
                    all.push(entry);
                }

                Ok(Fields(all))
            }
        }

        deserializer.deserialize_map(Entries)
    }
}

/// `start_time` as "Start time".
fn name(key: &str) -> String {
    let words = key.replace('_', " ");
    let mut letters = words.trim().chars();
    match letters.next() {
        Some(first) => plain(&first.to_uppercase().chain(letters).collect::<String>()),
        None => format!("\"{}\"", plain(key)),
    }
}

fn value_text(value: &RawValue) -> String {
    match serde_json::from_str(value.get()) {
        Ok(Value::String(text)) if text.trim().is_empty() => format!("\"{}\"", plain(&text)),
        Ok(Value::String(text)) => plain(&text),
        Ok(Value::Bool(true)) => "Yes".to_owned(),
        Ok(Value::Bool(false)) => "No".to_owned(),
        Ok(Value::Array(items)) if are_alike(&items) => {
            let items: Vec<&RawValue> = serde_json::from_str(value.get()).unwrap_or_default();
            let items: Vec<String> = items.into_iter().map(value_text).collect();
            items.join("\n")
        }
        _ => json(value.get()),
    }
}

/// Whether a list has only texts, only numbers, or only yes and no.
fn are_alike(items: &[Value]) -> bool {
    !items.is_empty()
        && (items.iter().all(Value::is_string)
            || items.iter().all(Value::is_number)
            || items.iter().all(Value::is_boolean))
}

/// A line break is shown as one, and can still be told from the end of the value.
pub(crate) fn plain(text: &str) -> String {
    shown(text, "\\n\n")
}

/// Between the parts of JSON a line break means nothing, and inside its texts there is none.
fn json(text: &str) -> String {
    shown(text, "\n")
}

/// Writes out each letter that could hide, pass for another line or change the direction of
/// the text, as JSON would.
fn shown(text: &str, line_break: &str) -> String {
    let mut shown = String::with_capacity(text.len());
    for letter in text.chars() {
        if letter == '\n' {
            shown.push_str(line_break);
        } else if is_hidden(letter) {
            let mut units = [0; 2];
            for unit in letter.encode_utf16(&mut units) {
                shown.push_str(&format!("\\u{unit:04x}"));
            }
        } else {
            shown.push(letter);
        }
    }

    shown
}

/// Not the joiners and variation selectors, which emoji and some scripts need.
fn is_hidden(letter: char) -> bool {
    letter.is_control()
        || matches!(
            letter,
            '\u{ad}'
                | '\u{34f}'
                | '\u{61c}'
                | '\u{115f}'..='\u{1160}'
                | '\u{17b4}'..='\u{17b5}'
                | '\u{180e}'
                | '\u{200b}'
                | '\u{200e}'..='\u{200f}'
                | '\u{2028}'..='\u{202e}'
                | '\u{2060}'..='\u{206f}'
                | '\u{2800}'
                | '\u{3164}'
                | '\u{feff}'
                | '\u{ffa0}'
                | '\u{fff0}'..='\u{fffb}'
                | '\u{e0000}'..='\u{e0fff}'
        )
}

#[cfg(test)]
mod tests {
    use super::*;

    fn input(json: &str) -> Input {
        Input::of(serde_json::from_str(json).unwrap())
    }

    fn values(json: &str) -> Vec<(String, String)> {
        input(json).fields
    }

    fn pair(name: &str, value: &str) -> (String, String) {
        (name.to_owned(), value.to_owned())
    }

    #[test]
    fn texts_numbers_and_lists_are_written_out_in_their_order() {
        let shown = values(
            r#"{"title":"Feed the starter","start_time":"2027-01-02T08:00:00Z","guests":2,
                "all_day":false,"remind":[10,60],"invite":["Sam","Alex, and others"]}"#,
        );
        assert_eq!(
            shown,
            [
                pair("Title", "Feed the starter"),
                pair("Start time", "2027-01-02T08:00:00Z"),
                pair("Guests", "2"),
                pair("All day", "No"),
                pair("Remind", "10\n60"),
                pair("Invite", "Sam\nAlex, and others"),
            ]
        );
    }

    #[test]
    fn what_is_not_simple_stays_json_in_its_value() {
        let shown = values(r#"{"place":{"lat":1.50},"mixed":["a",1],"none":null,"empty":[]}"#);
        assert_eq!(
            shown,
            [
                pair("Place", r#"{"lat":1.50}"#),
                pair("Mixed", r#"["a",1]"#),
                pair("None", "null"),
                pair("Empty", "[]"),
            ]
        );
    }

    #[test]
    fn no_digit_and_no_repeated_name_is_lost() {
        let json = r#"{"amount":12345678901234567890123,"to":"Sam","to":"Alex"}"#;
        let shown = input(json);
        assert_eq!(
            shown.fields,
            [
                pair("Amount", "12345678901234567890123"),
                pair("To", "Sam"),
                pair("To", "Alex"),
            ]
        );
        assert_eq!(shown.raw, json);
    }

    #[test]
    fn a_line_break_in_a_value_is_marked() {
        let shown = values(r#"{"note":"Bring flour\nAmount: 5"}"#);
        assert_eq!(shown, [pair("Note", "Bring flour\\n\nAmount: 5")]);
    }

    #[test]
    fn letters_that_hide_or_turn_the_text_around_are_written_out() {
        let shown =
            input("{\"to\u{200b}\":\"Sam\u{202e}xelA\u{2028}\u{e0041} ❤\u{fe0f}\",\"n\":\"\"}");
        assert_eq!(
            shown.fields,
            [
                pair("To\\u200b", "Sam\\u202exelA\\u2028\\udb40\\udc41 ❤\u{fe0f}"),
                pair("N", "\"\""),
            ]
        );
        assert!(!shown.raw.contains('\u{202e}'));
    }

    #[test]
    fn a_name_without_words_is_quoted() {
        assert_eq!(
            values(r#"{"_":1,"":2}"#),
            [pair("\"_\"", "1"), pair("\"\"", "2")]
        );
    }

    #[test]
    fn what_is_not_an_object_stays_json() {
        let shown = input(r#"["a",1]"#);
        assert!(shown.fields.is_empty());
        assert_eq!(shown.raw, "[\n  \"a\",\n  1\n]");
        assert_eq!(input("{}").raw, "{}");
    }
}
