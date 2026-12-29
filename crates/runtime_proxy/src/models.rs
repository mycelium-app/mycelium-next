//! Which models a request names.

use std::{collections::BTreeSet, fmt};

use runtime_protocol::id::ModelId;
use serde::{
    Deserialize, Deserializer,
    de::{Error, MapAccess, Visitor},
};
use serde_json::value::RawValue;

/// Every field in order, repeated ones too: the provider may read another one
/// of them than we would.
struct Fields<'a>(Vec<(String, &'a RawValue)>);

impl<'de> Deserialize<'de> for Fields<'de> {
    fn deserialize<D: Deserializer<'de>>(deserializer: D) -> Result<Self, D::Error> {
        struct FieldsVisitor;

        impl<'de> Visitor<'de> for FieldsVisitor {
            type Value = Fields<'de>;

            fn expecting(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
                formatter.write_str("an object")
            }

            fn visit_map<A: MapAccess<'de>>(self, mut map: A) -> Result<Self::Value, A::Error> {
                let mut fields = Vec::new();
                while let Some(field) = map.next_entry()? {
                    fields.push(field);
                }

                Ok(Fields(fields))
            }
        }

        deserializer.deserialize_map(FieldsVisitor)
    }
}

/// Fails if the request names no model, or could choose one in a way that
/// cannot be checked.
pub fn named_in(request: &[u8]) -> Result<BTreeSet<ModelId>, serde_json::Error> {
    let mut models = BTreeSet::new();
    let mut nested = Vec::new();
    let Fields(fields) = serde_json::from_slice(request)?;
    let mut named = fields.iter().filter(|(name, _)| name == "model").peekable();
    if named.peek().is_none() || named.any(|(_, model)| model.get() == "null") {
        return Err(Error::missing_field("model"));
    }

    for (name, value) in fields {
        if !name.is_ascii() {
            return Err(Error::custom("a field has an unusual name"));
        }

        match name.to_uppercase().as_str() {
            "PRESET" => return Err(Error::custom("presets are not supported")),
            "TOOLS" | "PLUGINS" | "FALLBACKS" => {
                let entries: Option<Vec<Fields<'_>>> = serde_json::from_str(value.get())?;
                nested.extend(entries.into_iter().flatten().flat_map(|entry| entry.0));
            }
            _ => add(&name, value, &mut models)?,
        }
    }

    for (name, value) in nested {
        add(&name, value, &mut models)?;
    }

    Ok(models)
}

fn add(
    name: &str,
    value: &RawValue,
    models: &mut BTreeSet<ModelId>,
) -> Result<(), serde_json::Error> {
    match name.to_uppercase().as_str() {
        "MODEL" | "MODELS" if name != "model" && name != "models" => {
            return Err(Error::custom("a model is named in an unusual way"));
        }
        "MODEL" => {
            models.extend(serde_json::from_str::<Option<ModelId>>(value.get())?);
        }
        "MODELS" => {
            let named: Option<Vec<ModelId>> = serde_json::from_str(value.get())?;
            models.extend(named.into_iter().flatten());
        }
        _ => {}
    }

    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    fn named(request: &str) -> Option<Vec<String>> {
        let models = named_in(request.as_bytes()).ok()?;

        Some(models.iter().map(ToString::to_string).collect())
    }

    #[test]
    fn every_way_to_name_a_model_is_found() {
        for (request, models) in [
            (r#"{"model":"a","messages":[{"model":"text"}]}"#, vec!["a"]),
            (r#"{"model":"a","model":"b"}"#, vec!["a", "b"]),
            (r#"{"model":"a","\u006dodel":"b"}"#, vec!["a", "b"]),
            (r#"{"model":"a","models":["b","c"]}"#, vec!["a", "b", "c"]),
            (r#"{"model":"a","tools":[{"model":"b"}]}"#, vec!["a", "b"]),
            (r#"{"model":"a","tools":[{"model":null}]}"#, vec!["a"]),
            (
                r#"{"model":"a","tools":[{"input_schema":{"model":{}}}]}"#,
                vec!["a"],
            ),
            (r#"{"model":"a","models":null,"tools":null}"#, vec!["a"]),
        ] {
            assert_eq!(
                named(request),
                Some(models.into_iter().map(String::from).collect()),
                "{request}"
            );
        }
    }

    #[test]
    fn a_request_whose_model_is_unclear_is_refused() {
        for request in [
            "",
            "[]",
            "{}",
            r#"{"model":null}"#,
            r#"{"model":"a","model":null}"#,
            r#"{"Model":"a"}"#,
            r#"{"model":"a","MODEL":"b"}"#,
            r#"{"model":"a","model\u017f":["b"]}"#,
            r#"{"models":["a"]}"#,
            r#"{"tools":[{"model":"a"}]}"#,
            r#"{"model":"a","fallbacks":["b"]}"#,
            r#"{"model":"a","fallbac\u212as":[{"model":"b"}]}"#,
            r#"{"model":["a"]}"#,
            r#"{"model":"a","preset":"b"}"#,
            r#"{"model":"a"}{"model":"b"}"#,
        ] {
            assert_eq!(named(request), None, "{request}");
        }
    }
}
