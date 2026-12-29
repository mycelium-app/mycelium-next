use std::fmt;

use serde::{
    Deserialize, Deserializer,
    de::{MapAccess, Visitor},
};
use serde_json::value::RawValue;

const DEEPEST: usize = 128;

/// The one way to write this JSON that RFC 8785 allows. `None` if it is not JSON,
/// names a member twice, or has a number or a depth that cannot be written.
pub(super) fn canonical(json: &str) -> Option<String> {
    let value = serde_json::from_str(json).ok()?;
    let mut written = String::with_capacity(json.len());
    write_value(value, DEEPEST, &mut written)?;
    Some(written)
}

struct Members<'a>(Vec<(String, &'a RawValue)>);

impl<'de: 'a, 'a> Deserialize<'de> for Members<'a> {
    fn deserialize<D: Deserializer<'de>>(from: D) -> Result<Self, D::Error> {
        struct Reader;

        impl<'de> Visitor<'de> for Reader {
            type Value = Members<'de>;

            fn expecting(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
                formatter.write_str("an object")
            }

            fn visit_map<A: MapAccess<'de>>(self, mut map: A) -> Result<Self::Value, A::Error> {
                let mut members = Vec::new();
                while let Some(member) = map.next_entry()? {
                    members.push(member);
                }

                Ok(Members(members))
            }
        }

        from.deserialize_map(Reader)
    }
}

fn write_value(value: &RawValue, depth_left: usize, to: &mut String) -> Option<()> {
    let json = value.get();
    let depth_left = depth_left.checked_sub(1)?;
    match json.as_bytes().first()? {
        b'{' => {
            let Members(mut members) = serde_json::from_str(json).ok()?;
            members.sort_by(|(one, _), (other, _)| one.encode_utf16().cmp(other.encode_utf16()));
            if members.windows(2).any(|pair| pair[0].0 == pair[1].0) {
                return None;
            }

            to.push('{');
            for (place, (name, member)) in members.into_iter().enumerate() {
                if place > 0 {
                    to.push(',');
                }

                to.push_str(&serde_json::to_string(&name).ok()?);
                to.push(':');
                write_value(member, depth_left, to)?;
            }

            to.push('}');
        }
        b'[' => {
            let items: Vec<&RawValue> = serde_json::from_str(json).ok()?;
            to.push('[');
            for (place, item) in items.into_iter().enumerate() {
                if place > 0 {
                    to.push(',');
                }

                write_value(item, depth_left, to)?;
            }

            to.push(']');
        }
        b'"' => {
            let text: String = serde_json::from_str(json).ok()?;
            to.push_str(&serde_json::to_string(&text).ok()?);
        }
        b'-' | b'0'..=b'9' => write_number(json.parse().ok()?, to)?,
        _ => to.push_str(json),
    }

    Some(())
}

/// As ECMAScript writes a number.
fn write_number(number: f64, to: &mut String) -> Option<()> {
    if !number.is_finite() {
        return None;
    }

    if number == 0.0 {
        to.push('0');
        return Some(());
    }

    if number < 0.0 {
        to.push('-');
    }

    let shortest = format!("{:e}", number.abs());
    let (digits, exponent) = shortest.split_once('e')?;
    let digits = digits.replace('.', "");
    let exponent: i32 = exponent.parse().ok()?;
    let before_point = exponent + 1;
    match before_point {
        1..=21 => {
            let before_point = usize::try_from(before_point).ok()?;
            if digits.len() <= before_point {
                to.push_str(&digits);
                to.push_str(&"0".repeat(before_point - digits.len()));
            } else {
                to.push_str(&digits[..before_point]);
                to.push('.');
                to.push_str(&digits[before_point..]);
            }
        }
        -5..=0 => {
            to.push_str("0.");
            to.push_str(&"0".repeat(usize::try_from(-before_point).ok()?));
            to.push_str(&digits);
        }
        _ => {
            to.push_str(&digits[..1]);
            if digits.len() > 1 {
                to.push('.');
                to.push_str(&digits[1..]);
            }

            to.push_str(&format!("e{exponent:+}"));
        }
    }

    Some(())
}

#[cfg(test)]
mod tests {
    use super::canonical;

    #[test]
    fn numbers_are_written_as_ecmascript_does() {
        let cases = [
            ("0", "0"),
            ("-0.0", "0"),
            ("1.0", "1"),
            ("-1.50", "-1.5"),
            ("1e21", "1e+21"),
            ("1e20", "100000000000000000000"),
            ("123456789012345680000", "123456789012345680000"),
            ("0.000001", "0.000001"),
            ("0.0000001", "1e-7"),
            ("1.25e-9", "1.25e-9"),
            ("333333333.33333329", "333333333.3333333"),
            ("9007199254740993", "9007199254740992"),
            ("5e-324", "5e-324"),
            ("1.7976931348623157e308", "1.7976931348623157e+308"),
        ];
        for (json, expected) in cases {
            assert_eq!(canonical(json).as_deref(), Some(expected), "{json}");
        }
    }

    #[test]
    fn names_are_ordered_by_their_utf_16_units() {
        let json = r#"{"\ufb33":1,"\ud83d\ude00":2,"a":{ "c":[ ], "b":"\u0001/" }}"#;

        assert_eq!(
            canonical(json).unwrap(),
            "{\"a\":{\"b\":\"\\u0001/\",\"c\":[]},\"\u{1f600}\":2,\"\u{fb33}\":1}"
        );
    }

    #[test]
    fn what_has_no_canonical_form_is_refused() {
        assert_eq!(canonical("1e999"), None);
        assert_eq!(canonical("{"), None);
        assert_eq!(canonical(r#"{"a":1,"b":2,"\u0061":3}"#), None);
        assert_eq!(canonical(&"[".repeat(200_000)), None);
        let deep = "[".repeat(500) + &"]".repeat(500);
        assert_eq!(canonical(&deep), None);
    }
}
