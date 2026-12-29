use gpui_kit::{Pixels, px};
use serde::{Deserialize, Deserializer, Serialize, de::DeserializeOwned};
use serde_json::{Map, Value};

macro_rules! option {
    ($(#[$doc:meta])* $name:ident { $first:ident: $first_label:literal, $($value:ident: $label:literal,)* } default $default:ident) => {
        $(#[$doc])*
        #[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
        #[serde(rename_all = "snake_case")]
        pub enum $name {
            $first,
            $($value,)*
        }

        impl $name {
            pub const ALL: &[Self] = &[Self::$first, $(Self::$value,)*];

            /// The name the person sees.
            pub fn label(self) -> &'static str {
                match self {
                    Self::$first => $first_label,
                    $(Self::$value => $label,)*
                }
            }
        }

        impl Default for $name {
            fn default() -> Self {
                Self::$default
            }
        }
    };
}

option!(Theme { System: "System", Light: "Light", Dark: "Dark", } default System);

option!(
    /// `System` is the accent colour of the desktop, or neutral if it has none.
    Accent {
        System: "System",
        Neutral: "Neutral",
        Blue: "Blue",
        Violet: "Violet",
        Amber: "Amber",
        Rose: "Rose",
        Green: "Green",
    } default Blue
);

option!(TextSize {
    Small: "Small",
    Default: "Default",
    Large: "Large",
    ExtraLarge: "Extra large",
} default Default);

option!(Density { Comfortable: "Comfortable", Compact: "Compact", } default Comfortable);

option!(ChatWidth { Comfortable: "Comfortable", Wide: "Wide", Full: "Full", } default Comfortable);

option!(CodeSize { Smaller: "Smaller", Regular: "Regular", Bigger: "Bigger", } default Regular);

option!(ReduceMotion { System: "System", On: "On", Off: "Off", } default System);

option!(Times { Relative: "Relative", Absolute: "Absolute", } default Relative);

impl TextSize {
    pub(crate) fn scale(self) -> f32 {
        match self {
            Self::Small => 0.9,
            Self::Default => 1.,
            Self::Large => 1.15,
            Self::ExtraLarge => 1.3,
        }
    }
}

impl Density {
    pub(crate) fn scale(self) -> f32 {
        match self {
            Self::Comfortable => 1.,
            Self::Compact => 0.8,
        }
    }
}

impl CodeSize {
    pub(crate) fn scale(self) -> f32 {
        match self {
            Self::Smaller => 0.9,
            Self::Regular => 1.,
            Self::Bigger => 1.2,
        }
    }
}

impl ChatWidth {
    /// The widest a chat's text may be, or `None` for the whole window.
    pub fn widest(self) -> Option<Pixels> {
        match self {
            Self::Comfortable => Some(px(720.)),
            Self::Wide => Some(px(920.)),
            Self::Full => None,
        }
    }
}

/// What the person chose, for every app on this computer.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default)]
pub struct Appearance {
    #[serde(deserialize_with = "or_default")]
    pub theme: Theme,
    #[serde(deserialize_with = "or_default")]
    pub accent: Accent,
    #[serde(deserialize_with = "or_default")]
    pub text_size: TextSize,
    #[serde(deserialize_with = "or_default")]
    pub density: Density,
    #[serde(deserialize_with = "or_default")]
    pub chat_width: ChatWidth,
    #[serde(deserialize_with = "or_default")]
    pub code_size: CodeSize,
    #[serde(deserialize_with = "or_default")]
    pub reduce_motion: ReduceMotion,
    #[serde(deserialize_with = "or_default")]
    pub times: Times,
}

impl Appearance {
    /// The options of a file, with the default for each one that is missing or
    /// that this version does not know.
    pub(crate) fn of(options: Map<String, Value>) -> Self {
        serde_json::from_value(Value::Object(options)).unwrap_or_default()
    }

    pub(crate) fn changes_since(self, before: Self) -> Map<String, Value> {
        let options = |of: Self| match serde_json::to_value(of) {
            Ok(Value::Object(options)) => options,
            _ => Map::new(),
        };
        let before = options(before);
        options(self)
            .into_iter()
            .filter(|(option, value)| before.get(option) != Some(value))
            .collect()
    }
}

fn or_default<'de, D: Deserializer<'de>, T: Default + DeserializeOwned>(
    value: D,
) -> Result<T, D::Error> {
    let value = Value::deserialize(value)?;
    Ok(serde_json::from_value(value).unwrap_or_default())
}
