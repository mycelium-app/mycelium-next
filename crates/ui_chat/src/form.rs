//! The fields an agent asks a person to fill in.

use std::collections::BTreeSet;

use agent_client_protocol::v2::schema::{
    CreateElicitationResponse, ElicitationAcceptAction, ElicitationAction, ElicitationContentValue,
    ElicitationPropertySchema, ElicitationSchema, EnumOption, MultiSelectItems, StringFormat,
};
use gpui_kit::{
    component::{
        ActiveTheme, Sizable, StyledExt,
        checkbox::Checkbox,
        input::InputState,
        radio::{Radio, RadioGroup},
    },
    prelude::FluentBuilder,
    *,
};
use runtime_protocol::raw::RawJson;
use ui_appearance::{TextBox, field, palette, problem, text};

use crate::touch;

pub struct Form {
    fields: Vec<Field>,
}

struct Field {
    name: String,
    title: SharedString,
    description: Option<String>,
    required: bool,
    control: Control,
    error: Option<SharedString>,
}

enum Control {
    Text {
        input: Entity<InputState>,
        shortest: usize,
        longest: usize,
        format: Option<StringFormat>,
    },
    Number {
        input: Entity<InputState>,
        whole: bool,
        smallest: f64,
        largest: f64,
    },
    One {
        options: Vec<Choice>,
        chosen: Option<usize>,
    },
    Many {
        options: Vec<Choice>,
        chosen: BTreeSet<usize>,
        fewest: usize,
        most: usize,
    },
}

struct Choice {
    title: String,
    description: Option<String>,
    value: ElicitationContentValue,
}

impl Form {
    /// Nothing when a field is of a kind this app does not know.
    pub fn new(schema: &ElicitationSchema, window: &mut Window, cx: &mut App) -> Option<Self> {
        let required = schema.required.clone().unwrap_or_default();
        let properties = schema.properties.iter();
        let fields = properties.map(|(name, property)| {
            let required = required.contains(name);
            Field::new(name, property, required, window, cx)
        });
        let fields: Option<Vec<Field>> = fields.collect();
        Some(Self { fields: fields? })
    }

    /// The answer for the agent, or nothing when a field needs attention. Those
    /// fields then say what is wrong, and the first one to type in has the focus.
    pub fn accept(&mut self, window: &mut Window, cx: &mut Context<Self>) -> Option<RawJson> {
        let mut content = Vec::new();
        for field in &mut self.fields {
            match field.value(cx) {
                Ok(value) => {
                    field.error = None;
                    content.extend(value.map(|value| (field.name.clone(), value)));
                }
                Err(error) => field.error = Some(error.into()),
            }
        }

        cx.notify();
        if let Some(wrong) = self.fields.iter().find(|field| field.error.is_some()) {
            if let Control::Text { input, .. } | Control::Number { input, .. } = &wrong.control {
                input.update(cx, |input, cx| input.focus(window, cx));
            }

            return None;
        }

        let accepted = ElicitationAcceptAction::new().content(Some(content.into_iter().collect()));
        response(ElicitationAction::Accept(accepted))
    }
}

/// Agrees to open the link an agent sent.
pub fn accept_link() -> Option<RawJson> {
    response(ElicitationAction::Accept(ElicitationAcceptAction::new()))
}

pub fn decline() -> Option<RawJson> {
    response(ElicitationAction::Decline)
}

fn response(action: ElicitationAction) -> Option<RawJson> {
    RawJson::of(&CreateElicitationResponse::new(action)).ok()
}

impl Field {
    fn new(
        name: &str,
        property: &ElicitationPropertySchema,
        required: bool,
        window: &mut Window,
        cx: &mut App,
    ) -> Option<Self> {
        let mut input = |value: Option<String>| {
            cx.new(|cx| InputState::new(window, cx).default_value(value.unwrap_or_default()))
        };
        let (title, description, control) = match property {
            ElicitationPropertySchema::String(text) => {
                let named = text.one_of.as_ref().map(|options| titled(options));
                let plain = text.enum_values.as_ref().map(|values| untitled(values));
                let control = match named.or(plain) {
                    Some(options) => {
                        let default = text.default.clone().map(ElicitationContentValue::String);
                        let chosen = options
                            .iter()
                            .position(|option| Some(&option.value) == default.as_ref());
                        Control::One { options, chosen }
                    }
                    None => Control::Text {
                        input: input(text.default.clone()),
                        shortest: text.min_length.unwrap_or(0) as usize,
                        longest: text.max_length.map_or(usize::MAX, |most| most as usize),
                        format: text.format.clone(),
                    },
                };
                (&text.title, &text.description, control)
            }
            ElicitationPropertySchema::Number(number) => {
                let control = Control::Number {
                    input: input(number.default.map(|default| default.to_string())),
                    whole: false,
                    smallest: number.minimum.unwrap_or(f64::NEG_INFINITY),
                    largest: number.maximum.unwrap_or(f64::INFINITY),
                };
                (&number.title, &number.description, control)
            }
            ElicitationPropertySchema::Integer(number) => {
                let control = Control::Number {
                    input: input(number.default.map(|default| default.to_string())),
                    whole: true,
                    smallest: number
                        .minimum
                        .map_or(f64::NEG_INFINITY, |least| least as f64),
                    largest: number.maximum.map_or(f64::INFINITY, |most| most as f64),
                };
                (&number.title, &number.description, control)
            }
            ElicitationPropertySchema::Boolean(answer) => {
                let options = [("Yes", true), ("No", false)].map(|(title, value)| Choice {
                    title: title.to_owned(),
                    description: None,
                    value: ElicitationContentValue::Boolean(value),
                });
                let control = Control::One {
                    options: options.into(),
                    chosen: answer.default.map(|yes| usize::from(!yes)),
                };
                (&answer.title, &answer.description, control)
            }
            ElicitationPropertySchema::Array(many) => {
                let options = match &many.items {
                    MultiSelectItems::String(items) => untitled(&items.values),
                    MultiSelectItems::Titled(items) => titled(&items.options),
                    _ => return None,
                };
                let default = untitled(many.default.as_deref().unwrap_or_default());
                let chosen = options.iter().enumerate().filter_map(|(index, option)| {
                    let mut default = default.iter();
                    default
                        .any(|default| default.value == option.value)
                        .then_some(index)
                });
                let control = Control::Many {
                    chosen: chosen.collect(),
                    options,
                    fewest: at_most_usize(many.min_items.unwrap_or(0)),
                    most: at_most_usize(many.max_items.unwrap_or(u64::MAX)),
                };
                (&many.title, &many.description, control)
            }
            _ => return None,
        };
        Some(Self {
            name: name.to_owned(),
            title: title.clone().unwrap_or_else(|| name.to_owned()).into(),
            description: description.clone(),
            required,
            control,
            error: None,
        })
    }

    /// What was filled in, or what to do about it.
    fn value(&self, cx: &App) -> Result<Option<ElicitationContentValue>, String> {
        let title = &self.title;
        match &self.control {
            Control::Text {
                input,
                shortest,
                longest,
                format,
            } => {
                let text = input.read(cx).value().trim().to_owned();
                let length = text.chars().count();
                if length == 0 {
                    return self.left_empty(format!("Enter {title}"));
                }

                if length < *shortest {
                    return Err(format!("{title} must be {shortest} characters or more"));
                }

                if length > *longest {
                    return Err(format!("{title} must be {longest} characters or fewer"));
                }

                if let Some(expected) = format.as_ref().and_then(|format| mismatch(format, &text)) {
                    return Err(format!("{title} must be {expected}"));
                }

                Ok(Some(ElicitationContentValue::String(text)))
            }
            Control::Number {
                input,
                whole,
                smallest,
                largest,
            } => {
                let text = input.read(cx).value().trim().to_owned();
                if text.is_empty() {
                    return self.left_empty(format!("Enter {title}"));
                }

                let value = if *whole {
                    let number = text.parse::<i64>();
                    let number = number.map_err(|_| format!("{title} must be a whole number"))?;
                    (number as f64, ElicitationContentValue::Integer(number))
                } else {
                    let number = text.parse::<f64>().ok().filter(|number| number.is_finite());
                    let number = number.ok_or_else(|| format!("{title} must be a number"))?;
                    (number, ElicitationContentValue::Number(number))
                };
                let (number, value) = value;
                if number < *smallest {
                    return Err(format!("{title} must be {smallest} or more"));
                }

                if number > *largest {
                    return Err(format!("{title} must be {largest} or less"));
                }

                Ok(Some(value))
            }
            Control::One { options, chosen } => match chosen {
                Some(chosen) => Ok(Some(options[*chosen].value.clone())),
                None => self.left_empty(format!("Choose {title}")),
            },
            Control::Many {
                options,
                chosen,
                fewest,
                most,
            } => {
                if chosen.is_empty() && !self.required {
                    return Ok(None);
                }

                let fewest = (*fewest).max(usize::from(self.required));
                if chosen.len() < fewest {
                    return Err(format!("Choose {fewest} or more for {title}"));
                }

                if chosen.len() > *most {
                    return Err(format!("Choose {most} or fewer for {title}"));
                }

                let texts = chosen.iter().filter_map(|index| {
                    if let ElicitationContentValue::String(text) = &options[*index].value {
                        Some(text.clone())
                    } else {
                        None
                    }
                });
                Ok(Some(ElicitationContentValue::StringArray(texts.collect())))
            }
        }
    }

    fn left_empty(&self, error: String) -> Result<Option<ElicitationContentValue>, String> {
        if self.required { Err(error) } else { Ok(None) }
    }

    fn group(&self, index: usize) -> Stateful<Div> {
        div()
            .id(("choices", index))
            .role(Role::Group)
            .aria_label(self.title.clone())
    }

    fn draw(&self, index: usize, cx: &mut Context<Form>) -> AnyElement {
        let is_touch = touch::is_on(cx);
        match &self.control {
            Control::Text { input, .. } | Control::Number { input, .. } => {
                TextBox::new(self.title.clone(), input)
                    .wrong(self.error.is_some())
                    .into_any_element()
            }
            Control::One { options, chosen } => {
                let radios = RadioGroup::vertical(("one", index))
                    .selected_index(*chosen)
                    .children(options.iter().enumerate().map(|(number, option)| {
                        Radio::new(ElementId::Name(format!("one-{index}-{number}").into()))
                            .label(option.title.clone())
                            .children(option.explanation(cx))
                            .when(is_touch, |radio| {
                                radio.large().items_center().min_h(touch::PRESSED)
                            })
                    }))
                    .on_change(cx.listener(move |this, picked, _, cx| {
                        if let Control::One { chosen, .. } = &mut this.fields[index].control {
                            *chosen = Some(*picked);
                            cx.notify();
                        }
                    }));
                self.group(index).child(radios).into_any_element()
            }
            Control::Many {
                options, chosen, ..
            } => {
                let boxes = options.iter().enumerate().map(|(number, option)| {
                    Checkbox::new(ElementId::Name(format!("many-{index}-{number}").into()))
                        .label(option.title.clone())
                        .children(option.explanation(cx))
                        .checked(chosen.contains(&number))
                        .when(is_touch, |checkbox| {
                            checkbox.large().items_center().min_h(touch::PRESSED)
                        })
                        .on_change(cx.listener(move |this, checked, _, cx| {
                            if let Control::Many { chosen, .. } = &mut this.fields[index].control {
                                if *checked {
                                    chosen.insert(number);
                                } else {
                                    chosen.remove(&number);
                                }

                                cx.notify();
                            }
                        }))
                });
                let boxes: Vec<Checkbox> = boxes.collect();
                self.group(index)
                    .flex()
                    .flex_col()
                    .gap_3()
                    .children(boxes)
                    .into_any_element()
            }
        }
    }
}

impl Choice {
    fn explanation(&self, cx: &App) -> Option<Div> {
        let explanation = self.description.clone()?;
        Some(
            div()
                .text_color(cx.theme().muted_foreground)
                .child(explanation),
        )
    }
}

impl Render for Form {
    fn render(&mut self, _: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let fields = self.fields.iter().enumerate().map(|(index, shown)| {
            let label = if shown.required {
                format!("{} *", shown.title)
            } else {
                shown.title.to_string()
            };
            let description = shown.description.clone().map(|description| {
                div()
                    .text_size(text(px(13.), cx))
                    .text_color(palette(cx).muted)
                    .child(description)
            });
            let error = shown.error.clone();
            let error = error.map(|error| problem(shown.name.clone(), error, cx));
            field(label, shown.draw(index, cx), cx)
                .children(description)
                .children(error)
        });
        let fields: Vec<Div> = fields.collect();
        div().v_flex().gap(px(14.)).children(fields)
    }
}

fn titled(options: &[EnumOption]) -> Vec<Choice> {
    let options = options.iter().map(|option| Choice {
        title: option.title.clone(),
        description: option.description.clone(),
        value: ElicitationContentValue::String(option.value.clone()),
    });
    options.collect()
}

fn untitled(values: &[String]) -> Vec<Choice> {
    let values = values.iter().map(|value| Choice {
        title: value.clone(),
        description: None,
        value: ElicitationContentValue::String(value.clone()),
    });
    values.collect()
}

/// What the text should have been, when it does not have the format.
fn mismatch(format: &StringFormat, text: &str) -> Option<&'static str> {
    let (fits, expected) = match format {
        StringFormat::Email => {
            let parts = text.split_once('@');
            let fits = parts.is_some_and(|(name, host)| !name.is_empty() && !host.is_empty());
            (fits, "an email address, such as sam@example.com")
        }
        StringFormat::Uri => {
            let parts = text.split_once(':');
            let fits = parts.is_some_and(|(scheme, rest)| {
                scheme.starts_with(|first: char| first.is_ascii_alphabetic()) && !rest.is_empty()
            });
            (fits, "a full address, such as https://example.com")
        }
        StringFormat::Date => (
            text.parse::<jiff::civil::Date>().is_ok(),
            "a date, such as 2026-03-27",
        ),
        StringFormat::DateTime => (
            text.parse::<jiff::Timestamp>().is_ok(),
            "a date and time with its offset, such as 2026-03-27T09:30:00Z",
        ),
        _ => return None,
    };
    (!fits).then_some(expected)
}

fn at_most_usize(number: u64) -> usize {
    usize::try_from(number).unwrap_or(usize::MAX)
}
