//! Reads how many tokens a reply used, while it passes through.

use std::{collections::BTreeSet, sync::Arc};

use hyper::{HeaderMap, header::CONTENT_TYPE};
use runtime_protocol::id::{AccountId, ModelId};
use serde_json::Value;

use crate::spending::{Book, Spent};

/// What does not fit is not counted.
const LONGEST: usize = 64 * 1024 * 1024;

/// How xAI counts a dollar.
const TICKS: f64 = 1e10;

/// Counts what it found when it is dropped, so also a reply that was cut off.
pub struct Reader {
    book: Arc<Book>,
    account: AccountId,
    /// What the request named, if that is a single model.
    asked: Option<ModelId>,
    is_stream: bool,
    /// The line of a stream that has not ended yet, or all of another reply.
    held: Vec<u8>,
    is_too_long: bool,
    usage: Usage,
}

impl Reader {
    pub fn new(
        book: Arc<Book>,
        account: AccountId,
        mut asked: BTreeSet<ModelId>,
        headers: &HeaderMap,
    ) -> Self {
        let kind = headers.get(CONTENT_TYPE);

        Self {
            book,
            account,
            asked: asked.pop_first().filter(|_| asked.is_empty()),
            is_stream: kind.is_some_and(|kind| kind.as_bytes().starts_with(b"text/event-stream")),
            held: Vec::new(),
            is_too_long: false,
            usage: Usage::default(),
        }
    }

    pub fn read(&mut self, bytes: &[u8]) {
        if !self.is_stream {
            self.hold(bytes);
            return;
        }

        for part in bytes.split_inclusive(|byte| *byte == b'\n') {
            self.hold(part);
            if part.ends_with(b"\n") {
                self.understand();
            }
        }
    }

    fn hold(&mut self, bytes: &[u8]) {
        self.is_too_long |= self.held.len() + bytes.len() > LONGEST;
        if !self.is_too_long {
            self.held.extend_from_slice(bytes);
        }
    }

    fn understand(&mut self) {
        let held = std::mem::take(&mut self.held);
        let is_too_long = std::mem::take(&mut self.is_too_long);
        let text = if self.is_stream {
            held.strip_prefix(b"data:").unwrap_or_default()
        } else {
            &held
        };
        let names_usage = text.windows(7).any(|part| part == b"\"usage\"");
        if names_usage
            && !is_too_long
            && let Ok(reply) = serde_json::from_slice(text)
        {
            self.usage.add(&reply);
        }
    }
}

impl Drop for Reader {
    fn drop(&mut self) {
        self.understand();
        let asked = self.asked.take();
        if let Some(spent) = std::mem::take(&mut self.usage).spent(asked) {
            self.book.count(self.account, &spent);
        }
    }
}

/// The newest number of each kind. A stream repeats them as they grow.
#[derive(Default)]
struct Usage {
    model: Option<ModelId>,
    input: Option<u64>,
    /// Part of `input`, except in Anthropic's format.
    cached: Option<u64>,
    written: Option<u64>,
    is_apart: bool,
    output: Option<u64>,
    dollars: Option<f64>,
}

impl Usage {
    /// Takes Anthropic's messages, OpenAI's responses and chat completions.
    fn add(&mut self, reply: &Value) {
        let inner = reply.get("message").or_else(|| reply.get("response"));
        let reply = inner.unwrap_or(reply);
        let number = |fields: &[&str]| {
            let usage = reply.get("usage")?;

            fields
                .iter()
                .find_map(|field| usage.pointer(field)?.as_u64())
        };
        let model = reply.get("model").and_then(Value::as_str);
        let apart = [
            number(&["/cache_read_input_tokens"]),
            number(&["/cache_creation_input_tokens"]),
        ];
        let is_total = number(&["/prompt_tokens"]).is_some();
        self.is_apart |= apart.iter().any(Option::is_some) && !is_total;
        let cached = number(&[
            "/input_tokens_details/cached_tokens",
            "/prompt_tokens_details/cached_tokens",
        ]);
        let written = number(&[
            "/input_tokens_details/cache_write_tokens",
            "/prompt_tokens_details/cache_write_tokens",
        ]);
        self.model = model.map(ModelId::new).or(self.model.take());
        self.input = number(&["/input_tokens", "/prompt_tokens"]).or(self.input);
        self.cached = apart[0].or(cached).or(self.cached);
        self.written = apart[1].or(written).or(self.written);
        self.output = number(&["/output_tokens", "/completion_tokens"]).or(self.output);
        let amount = |field: &str| reply.pointer(field).and_then(Value::as_f64);
        let ticks = amount("/usage/cost_in_usd_ticks").map(|ticks| ticks / TICKS);
        self.dollars = amount("/usage/cost").or(ticks).or(self.dollars);
    }

    /// `None` if the reply did not say.
    fn spent(self, asked: Option<ModelId>) -> Option<Spent> {
        if self.input.is_none() && self.output.is_none() && self.dollars.is_none() {
            return None;
        }

        let cached = self.cached.unwrap_or_default();
        let written = self.written.unwrap_or_default();
        let input = self.input.unwrap_or_default();
        let input = if self.is_apart {
            input
        } else {
            input.saturating_sub(cached.saturating_add(written))
        };

        Some(Spent {
            models: self.model.into_iter().chain(asked).collect(),
            input,
            cached,
            written,
            output: self.output.unwrap_or_default(),
            dollars: self.dollars,
        })
    }
}

#[cfg(test)]
mod tests {
    #![allow(clippy::unwrap_used)]

    use serde_json::json;

    use super::*;

    fn spent(replies: &[Value]) -> Option<(u64, u64, u64, u64)> {
        let mut usage = Usage::default();
        for reply in replies {
            usage.add(reply);
        }

        let spent = usage.spent(None)?;

        Some((spent.input, spent.cached, spent.written, spent.output))
    }

    #[test]
    fn each_format_says_what_was_used() {
        let anthropic = [
            json!({ "type": "message_start", "message": { "model": "small", "usage": {
                "input_tokens": 5, "cache_read_input_tokens": 100,
                "cache_creation_input_tokens": 10, "output_tokens": 1,
            } } }),
            json!({ "type": "message_delta", "usage": { "output_tokens": 20 } }),
            json!({ "type": "message_delta", "usage": { "output_tokens": 30 } }),
        ];
        assert_eq!(spent(&anthropic), Some((5, 100, 10, 30)));

        let responses = json!({ "type": "response.completed", "response": { "usage": {
            "input_tokens": 115, "input_tokens_details": { "cached_tokens": 100 },
            "output_tokens": 30,
        } } });
        assert_eq!(spent(&[responses]), Some((15, 100, 0, 30)));

        let chat = [
            json!({ "model": "small", "usage": null }),
            json!({ "model": "small", "usage": {
                "prompt_tokens": 115, "completion_tokens": 30,
                "prompt_tokens_details": { "cached_tokens": 100, "cache_write_tokens": 10 },
            } }),
        ];
        assert_eq!(spent(&chat), Some((5, 100, 10, 30)));

        let chat_with_other_names = json!({ "usage": {
            "prompt_tokens": 1100, "cache_read_input_tokens": 1000, "completion_tokens": 30,
        } });
        assert_eq!(spent(&[chat_with_other_names]), Some((100, 1000, 0, 30)));

        assert_eq!(spent(&[json!({ "input_tokens": 5 })]), None);
        assert_eq!(spent(&[json!({ "usage": "none" }), json!([])]), None);
    }

    #[test]
    fn a_cost_that_the_reply_states_is_in_dollars() {
        for usage in [
            json!({ "cost": 0.002 }),
            json!({ "cost_in_usd_ticks": 20_000_000 }),
        ] {
            let mut read = Usage::default();
            read.add(&json!({ "usage": usage }));

            assert_eq!(read.spent(None).unwrap().dollars, Some(0.002));
        }
    }
}
