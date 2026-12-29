//! Reads a provider's list of models. Each provider has fields of its own for what
//! is not in OpenAI's list.

use std::collections::HashMap;

use runtime_protocol::{account::OfferedModel, id::ModelId};
use serde_json::Value;

use crate::spending::{Spent, millionths};

const CONTEXT: [&str; 8] = [
    "/context_length",
    "/context_window",
    "/context_size",
    "/max_context_length",
    "/max_input_tokens",
    "/max_model_len",
    "/metadata/context_length",
    "/limit/context",
];

const TOOLS: [&str; 7] = [
    "/capabilities/function_calling",
    "/capabilities/tools",
    "/capabilities/tools/supported",
    "/features/tool_use",
    "/model_spec/capabilities/supportsFunctionCalling",
    "/supports_tool_calling",
    "/supports_tools",
];

/// Lists of what a model can do, and how they name tools.
const FEATURES: [&str; 3] = ["supported_parameters", "supported_features", "features"];
const TOOL_FEATURES: [&str; 2] = ["tools", "function-calling"];

/// The fields for input, output, cached input and input that is written to the
/// cache, as far as a list has them, and what one of their units is in dollars for
/// a token. Without a unit, a text is for one token and a number for a million:
/// OpenRouter and Chutes use the same field in these two ways.
const PRICES: [(&[&str], Option<f64>); 8] = [
    (
        &[
            "/pricing/prompt",
            "/pricing/completion",
            "/pricing/input_cache_read",
            "/pricing/input_cache_write",
        ],
        None,
    ),
    // Synthetic also has a price for writing, but it is always 0.
    (
        &[
            "/pricing/prompt",
            "/pricing/completion",
            "/pricing/input_cache_reads",
        ],
        None,
    ),
    (
        &[
            "/pricing/input",
            "/pricing/output",
            "/pricing/input_cache_read",
            "/pricing/input_cache_write",
        ],
        None,
    ),
    (
        &[
            "/metadata/pricing/input_tokens",
            "/metadata/pricing/output_tokens",
            "/metadata/pricing/cache_read_tokens",
        ],
        None,
    ),
    (
        &[
            "/model_spec/pricing/input/usd",
            "/model_spec/pricing/output/usd",
            "/model_spec/pricing/cache_input/usd",
            "/model_spec/pricing/cache_write/usd",
        ],
        None,
    ),
    (
        &[
            "/input_price",
            "/output_price",
            "/cached_price",
            "/caching_price",
        ],
        Some(1.0),
    ),
    (
        &[
            "/input_token_price_per_m",
            "/output_token_price_per_m",
            "/pricing/input_cache_read/price_per_m",
            "/pricing/input_cache_write/price_per_m",
        ],
        Some(1e-10),
    ),
    (
        &[
            "/prompt_text_token_price",
            "/completion_text_token_price",
            "/cached_prompt_text_token_price",
        ],
        Some(1e-10),
    ),
];

/// In dollars for one token.
#[derive(Clone, Copy, Debug, Default, PartialEq)]
pub struct Prices {
    pub input: Option<f64>,
    pub output: Option<f64>,
    pub cached: Option<f64>,
    pub written: Option<f64>,
}

impl Prices {
    fn of(model: &Value) -> Self {
        let known = |place: usize| {
            PRICES.iter().find_map(|(fields, unit)| {
                let field = model.pointer(fields.get(place)?)?;

                price(field, *unit)
            })
        };

        Self {
            input: known(0),
            output: known(1),
            cached: known(2),
            written: known(3),
        }
    }

    /// Without a price of their own, cached tokens cost what others do.
    pub fn cost(&self, spent: &Spent) -> Option<f64> {
        let input = self.input?;
        let parts = [
            (spent.input, input),
            (spent.cached, self.cached.unwrap_or(input)),
            (spent.written, self.written.unwrap_or(input)),
            (spent.output, self.output?),
        ];

        Some(
            parts
                .iter()
                .map(|(count, price)| *count as f64 * price)
                .sum(),
        )
    }
}

/// `None` if this is not a list of models.
pub fn read(list: &[u8]) -> Option<Vec<OfferedModel>> {
    read_with(list, model)
}

pub fn prices(list: &[u8]) -> Option<HashMap<ModelId, Prices>> {
    let named = read_with(list, |model| {
        Some((ModelId::new(model.get("id")?.as_str()?), Prices::of(model)))
    });

    Some(named?.into_iter().collect())
}

fn read_with<T>(list: &[u8], read: impl Fn(&Value) -> Option<T>) -> Option<Vec<T>> {
    let list: Value = serde_json::from_slice(list).ok()?;
    let models = list.get("data").unwrap_or(&list).as_array()?;

    Some(models.iter().filter_map(read).collect())
}

fn model(model: &Value) -> Option<OfferedModel> {
    let id = model.get("id")?.as_str()?;
    let name = ["name", "display_name"]
        .iter()
        .find_map(|field| model.get(field)?.as_str());
    let prices = Prices::of(model);
    let for_a_million = |price: f64| millionths(price * 1e6);

    Some(OfferedModel {
        model: ModelId::new(id),
        name: name.unwrap_or(id).to_owned(),
        context_tokens: CONTEXT
            .iter()
            .find_map(|field| model.pointer(field)?.as_u64())
            .filter(|tokens| *tokens > 0),
        input_price: prices.input.map(for_a_million),
        output_price: prices.output.map(for_a_million),
        can_use_tools: can_use_tools(model),
        efforts: Vec::new(),
        is_unconfirmed: false,
    })
}

/// In dollars for one token. OpenRouter gives -1 for a model that chooses among
/// others.
fn price(value: &Value, unit: Option<f64>) -> Option<f64> {
    let (number, usual_unit): (f64, f64) = match value {
        Value::String(text) => (text.trim_start_matches('$').parse().ok()?, 1.0),
        value => (value.as_f64()?, 1e-6),
    };

    (number.is_finite() && number >= 0.0).then(|| number * unit.unwrap_or(usual_unit))
}

fn can_use_tools(model: &Value) -> Option<bool> {
    let features = FEATURES
        .iter()
        .find_map(|field| model.get(field)?.as_array());
    if let Some(features) = features {
        let is_tools = |feature: &Value| TOOL_FEATURES.iter().any(|name| feature == name);

        return Some(features.iter().any(is_tools));
    }

    TOOLS
        .iter()
        .find_map(|field| model.pointer(field)?.as_bool())
}

#[cfg(test)]
mod tests {
    #![allow(clippy::unwrap_used)]

    use serde_json::json;

    use super::*;

    type Known = (Option<u64>, Option<u64>, Option<u64>, Option<bool>);

    fn known(model: Value) -> Known {
        let list = json!({ "data": [model] }).to_string();
        let model = read(list.as_bytes()).unwrap().remove(0);

        (
            model.context_tokens,
            model.input_price,
            model.output_price,
            model.can_use_tools,
        )
    }

    #[test]
    fn what_cached_tokens_cost_is_read() {
        for (model, cached, written) in [
            (
                json!({ "pricing": {
                    "prompt": "$0.0000014", "completion": "$0.0000044",
                    "input_cache_reads": "$0.00000026", "input_cache_writes": "0",
                } }),
                0.26,
                None,
            ),
            (
                json!({
                    "input_price": 4e-6, "output_price": 2e-5,
                    "cached_price": 4e-7, "caching_price": 5e-6,
                }),
                0.4,
                Some(5.0),
            ),
            (
                json!({ "model_spec": { "pricing": {
                    "input": { "usd": 2.5 }, "output": { "usd": 7.5 },
                    "cache_input": { "usd": 0.25 }, "cache_write": { "usd": 3.125 },
                } } }),
                0.25,
                Some(3.125),
            ),
            (
                json!({
                    "input_token_price_per_m": 3000, "output_token_price_per_m": 12000,
                    "pricing": {
                        "prompt": { "price_per_m": 3000 },
                        "input_cache_read": { "price_per_m": 60 },
                        "input_cache_write": { "price_per_m": 3750 },
                    },
                }),
                0.006,
                Some(0.375),
            ),
        ] {
            let prices = Prices::of(&model);
            let for_a_million = |price: f64| (price * 1e12).round() / 1e6;

            assert_eq!(prices.cached.map(for_a_million), Some(cached), "{model}");
            assert_eq!(prices.written.map(for_a_million), written, "{model}");
            assert!(prices.input.is_some() && prices.output.is_some(), "{model}");
        }
    }

    #[test]
    fn what_each_provider_says_about_a_model_is_read() {
        let openrouter = json!({
            "id": "a", "context_length": 262_144,
            "pricing": { "prompt": "0.0000003", "completion": "0.00000002475" },
            "supported_parameters": ["max_tokens", "tools"],
        });
        assert_eq!(
            known(openrouter),
            (Some(262_144), Some(300_000), Some(24_750), Some(true))
        );

        let openrouter_router = json!({
            "id": "a", "context_length": 0,
            "pricing": { "prompt": "-1", "completion": "-1" },
            "supported_parameters": [],
        });
        assert_eq!(known(openrouter_router), (None, None, None, Some(false)));

        let anthropic = json!({
            "id": "a", "max_input_tokens": 1_000_000, "max_tokens": 128_000,
            "capabilities": { "effort": { "supported": true } },
        });
        assert_eq!(known(anthropic), (Some(1_000_000), None, None, None));

        let mistral = json!({
            "id": "a", "max_context_length": 32_768,
            "capabilities": { "function_calling": true },
        });
        assert_eq!(known(mistral), (Some(32_768), None, None, Some(true)));

        let groq = json!({ "id": "a", "context_window": 8192 });
        assert_eq!(known(groq), (Some(8192), None, None, None));

        let deepinfra = json!({
            "id": "a",
            "metadata": {
                "context_length": 262_144,
                "pricing": { "input_tokens": 0.1, "output_tokens": 0.15 },
            },
        });
        assert_eq!(
            known(deepinfra),
            (Some(262_144), Some(100_000), Some(150_000), None)
        );

        let chutes = json!({
            "id": "a", "context_length": 262_144,
            "pricing": { "prompt": 0.1, "completion": 0.32 },
            "supported_features": ["json_mode", "tools"],
        });
        assert_eq!(
            known(chutes),
            (Some(262_144), Some(100_000), Some(320_000), Some(true))
        );

        let synthetic = json!({
            "id": "a", "pricing": { "prompt": "$0.0000014", "completion": "$0.0000044" },
        });
        assert_eq!(
            known(synthetic),
            (None, Some(1_400_000), Some(4_400_000), None)
        );

        let vercel = json!({
            "id": "a", "context_window": 1_000_000,
            "pricing": { "input": "0.00001", "output": "0.00005" },
            "supported_parameters": ["stop"],
        });
        assert_eq!(
            known(vercel),
            (
                Some(1_000_000),
                Some(10_000_000),
                Some(50_000_000),
                Some(false)
            )
        );

        let requesty = json!({
            "id": "a", "context_window": 1_048_576, "input_price": 1.2e-6,
            "output_price": 4.2e-6, "pricing": [{ "input_price": 1.2e-6 }],
            "supports_tool_calling": true,
        });
        assert_eq!(
            known(requesty),
            (
                Some(1_048_576),
                Some(1_200_000),
                Some(4_200_000),
                Some(true)
            )
        );

        let novita = json!({
            "id": "a", "context_size": 1_048_576, "input_token_price_per_m": 3000,
            "output_token_price_per_m": 12_000, "features": ["serverless", "function-calling"],
            "pricing": { "prompt": { "price_per_m": 3000 } },
        });
        assert_eq!(
            known(novita),
            (Some(1_048_576), Some(300_000), Some(1_200_000), Some(true))
        );

        let venice = json!({
            "id": "a", "context_length": 1_000_000,
            "model_spec": {
                "pricing": { "input": { "usd": 1.75 }, "output": { "usd": 5.5 } },
                "capabilities": { "supportsFunctionCalling": true },
            },
        });
        assert_eq!(
            known(venice),
            (
                Some(1_000_000),
                Some(1_750_000),
                Some(5_500_000),
                Some(true)
            )
        );

        let xai = json!({
            "id": "a", "context_length": 131_072,
            "prompt_text_token_price": 12_500, "completion_text_token_price": 25_000,
        });
        assert_eq!(
            known(xai),
            (Some(131_072), Some(1_250_000), Some(2_500_000), None)
        );
    }

    #[test]
    fn cached_tokens_have_a_price_of_their_own_if_the_list_has_one() {
        let list = json!({ "data": [
            { "id": "a", "pricing": {
                "prompt": "0.000003", "completion": "0.000015",
                "input_cache_read": "0.0000003", "input_cache_write": "0.00000375",
            } },
            { "id": "b", "pricing": { "prompt": "0.000003", "completion": "0.000015" } },
            { "id": "c", "pricing": { "prompt": "-1", "completion": "-1" } },
        ] });
        let prices = prices(list.to_string().as_bytes()).unwrap();
        let spent = Spent {
            models: Vec::new(),
            input: 1000,
            cached: 100_000,
            written: 10_000,
            output: 2000,
            dollars: None,
        };

        let cost = |model| prices[&ModelId::new(model)].cost(&spent).map(millionths);
        assert_eq!(cost("a"), Some(3000 + 30_000 + 37_500 + 30_000));
        assert_eq!(cost("b"), Some(3000 + 300_000 + 30_000 + 30_000));
        assert_eq!(cost("c"), None);
    }

    #[test]
    fn a_model_with_odd_fields_is_kept() {
        let odd = json!({
            "id": "a", "context_length": "long", "pricing": "free", "capabilities": ["tools"],
        });

        assert_eq!(known(odd), (None, None, None, None));
    }

    #[test]
    fn only_a_list_of_models_is_read() {
        assert_eq!(read(b"[]"), Some(Vec::new()));
        for other in ["", "<html></html>", "{}", r#"{"data":{}}"#] {
            assert_eq!(read(other.as_bytes()), None, "{other}");
        }
    }
}
