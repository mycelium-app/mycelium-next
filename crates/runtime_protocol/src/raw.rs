use std::fmt;

use serde::{Deserialize, Serialize, de::DeserializeOwned};
use serde_json::{
    Value,
    value::{RawValue, to_raw_value},
};

/// JSON kept byte for byte as it arrived.
///
/// It only survives inside structs and externally tagged enums. Serde buffers
/// internally tagged, adjacently tagged, untagged and flattened types, which
/// fails to deserialise raw JSON.
#[derive(Clone, Serialize, Deserialize)]
#[serde(transparent)]
pub struct RawJson(Box<RawValue>);

impl RawJson {
    pub fn parse(json: String) -> serde_json::Result<Self> {
        RawValue::from_string(json).map(Self)
    }

    pub fn of<T: Serialize>(value: &T) -> serde_json::Result<Self> {
        to_raw_value(value).map(Self)
    }

    /// `new` with the fields that `old` has and `T` does not know, as a newer version
    /// may have written them. Fields inside other fields are kept too, but not those
    /// in the entries of a list.
    pub fn keeping_unknown<T>(new: &T, old: &Self) -> serde_json::Result<Self>
    where
        T: Serialize + DeserializeOwned,
    {
        let known = serde_json::to_value(old.read::<T>()?)?;
        let mut new = serde_json::to_value(new)?;
        add_unknown(&mut new, &known, old.read()?);
        Self::of(&new)
    }

    pub fn as_str(&self) -> &str {
        self.0.get()
    }

    pub fn read<T: DeserializeOwned>(&self) -> serde_json::Result<T> {
        serde_json::from_str(self.as_str())
    }
}

impl PartialEq for RawJson {
    fn eq(&self, other: &Self) -> bool {
        self.as_str() == other.as_str()
    }
}

impl Eq for RawJson {}

impl fmt::Debug for RawJson {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        formatter.write_str(self.as_str())
    }
}

fn add_unknown(new: &mut Value, known: &Value, old: Value) {
    let (Value::Object(new), Value::Object(known), Value::Object(old)) = (new, known, old) else {
        return;
    };

    for (name, old) in old {
        match (new.get_mut(&name), known.get(&name)) {
            (Some(new), Some(known)) => add_unknown(new, known, old),
            (None, None) => drop(new.insert(name, old)),
            _ => {}
        }
    }
}
