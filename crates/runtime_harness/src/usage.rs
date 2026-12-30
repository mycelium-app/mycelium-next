use agent_client_protocol::v2::schema;
use jiff::{Span, SpanRelativeTo, Timestamp as Instant, Unit};
use runtime_protocol::{
    command::ModelSummary,
    id::{ModelId, Timestamp},
    settings::Percent,
    usage::{RefusalReason, UsageWindow},
};
use serde::{Deserialize, Serialize};
use serde_json::Value;

use crate::{harness::Harness, spec::Spec};

const FULL: Percent = Percent::whole(100);
const WEEK_MS: u64 = 7 * 24 * 60 * 60 * 1000;
/// The library only knows this code with a feature Runtime does not use.
const OVERLOADED: i32 = -32004;

/// The provider turned a request away.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct Refusal {
    /// Set if only this model is refused.
    pub model: Option<ModelId>,
    pub reason: RefusalReason,
    /// When it may work again, if that is known.
    pub until: Option<Timestamp>,
}

/// The windows that decide whether an account can be used. Paid extras on top of
/// a plan are left out, because they are only used once the plan is full.
pub(crate) fn windows(
    harness: Harness,
    pools: &[schema::QuotaPool],
    offered: &[ModelSummary],
) -> Vec<UsageWindow> {
    let mut windows = Vec::new();
    for pool in pools {
        if harness.is_paid_extra(&pool.pool_id.0) {
            continue;
        }

        let models = match harness.limited_model(&pool.pool_id.0, pool.label.as_deref()) {
            Some(name) => offered
                .iter()
                .filter(|it| is_named(it, name))
                .map(|it| Some(it.model.clone()))
                .collect(),
            None => vec![None],
        };
        let reached =
            |meter: &schema::QuotaMeter| meter.status == Some(schema::QuotaMeterStatus::Exceeded);
        let is_exhausted = pool.state == Some(schema::QuotaPoolState::Exhausted)
            && !pool.meters.iter().any(reached);
        let used = |meter: &schema::QuotaMeter| meter.used_percent.unwrap_or_default();
        let fullest = pool
            .meters
            .iter()
            .max_by(|one, other| used(one).total_cmp(&used(other)))
            .filter(|_| is_exhausted);
        for meter in &pool.meters {
            let used = match meter.used_percent {
                _ if reached(meter) || fullest == Some(meter) => FULL,
                Some(used) => percent(used),
                None => continue,
            };
            windows.extend(models.iter().map(|model| UsageWindow {
                name: window_name(&pool.pool_id, &meter.meter_id),
                label: meter.label.clone(),
                length_ms: meter.window.as_deref().and_then(milliseconds),
                model: model.clone(),
                used,
                resets_at: meter.resets_at.as_deref().and_then(timestamp),
            }));
        }
    }

    windows
}

/// The windows in what Vibe says about its account. `None` if its plan has none.
pub(crate) fn vibe_windows(account: &Value) -> Option<Vec<UsageWindow>> {
    let budget = account.get("budget").filter(|budget| !budget.is_null())?;
    let window = |name: &str, said: &Value, resets_at: &str| {
        let used = said["usagePercentage"].as_f64()?;
        Some(UsageWindow {
            name: format!("vibe/{name}"),
            label: (name == "month").then(|| "Monthly limit".to_owned()),
            length_ms: (name == "week").then_some(WEEK_MS),
            model: None,
            used: percent(used),
            resets_at: said[resets_at].as_str().and_then(timestamp),
        })
    };
    let shorter = budget["windows"].as_array().into_iter().flatten();
    let shorter = shorter.filter(|said| said["name"] == "week");
    let shorter = shorter.filter_map(|said| window("week", said, "resetsAt"));
    Some(
        window("month", budget, "resetAt")
            .into_iter()
            .chain(shorter)
            .collect(),
    )
}

/// What an error says about the account, if it is about its usage.
pub(crate) fn refusal(
    spec: &Spec,
    error: &schema::Error,
    windows: &[UsageWindow],
) -> Option<Refusal> {
    let data = error.data.clone().unwrap_or_default();
    if error.code != schema::ErrorCode::QuotaExceeded {
        let is_too_fast = i32::from(error.code) == OVERLOADED || data["errorKind"] == "rate_limit";
        let is_used_up =
            error.code == schema::ErrorCode::InternalError && means_used_up(&error.message);
        let reason = match (is_too_fast, is_used_up) {
            (true, _) => RefusalReason::TooFast,
            (false, true) => RefusalReason::UsedUp,
            (false, false) => return None,
        };
        return Some(Refusal {
            model: None,
            reason,
            until: None,
        });
    }

    let data: schema::QuotaExceededErrorData = serde_json::from_value(data).unwrap_or_default();
    let pool = data.pool_id.as_ref();
    let is_for_one_model =
        pool.is_some_and(|pool| spec.harness.limited_model(&pool.0, None).is_some());
    let named = pool.zip(data.meter_id.as_ref());
    let named = named.map(|(pool, meter)| window_name(pool, meter));
    let full = windows.iter().filter(|window| {
        window.used >= FULL
            && (window.model.is_none() || window.model == spec.model)
            && named.as_ref().is_none_or(|name| *name == window.name)
    });
    let until = data.resets_at.as_deref().and_then(timestamp);
    Some(Refusal {
        model: spec.model.clone().filter(|_| is_for_one_model),
        reason: RefusalReason::UsedUp,
        until: until.or_else(|| full.filter_map(|window| window.resets_at).max()),
    })
}

fn percent(used: f64) -> Percent {
    Percent((used.clamp(0.0, 100.0) * 100.0).round() as u32)
}

fn window_name(pool: &schema::QuotaPoolId, meter: &schema::QuotaMeterId) -> String {
    format!("{}/{}", pool.0, meter.0)
}

/// Whether a limit for `name`, such as `opus`, is about this model.
fn is_named(model: &ModelSummary, name: &str) -> bool {
    let plain = |text: &str| -> String {
        let letters = text.chars().filter(|it| it.is_ascii_alphanumeric());
        letters.map(|it| it.to_ascii_lowercase()).collect()
    };
    let name = plain(name);
    plain(model.model.as_str()).contains(&name) || plain(&model.name).contains(&name)
}

fn milliseconds(duration: &str) -> Option<u64> {
    let span: Span = duration.parse().ok()?;
    let days = SpanRelativeTo::days_are_24_hours();
    let length = span.total((Unit::Millisecond, days)).ok()?;
    Some(length as u64)
}

fn timestamp(text: &str) -> Option<Timestamp> {
    let instant: Instant = text.parse().ok()?;
    let milliseconds = u64::try_from(instant.as_millisecond()).ok()?;
    Some(Timestamp(milliseconds))
}

/// Everything a turn used, read and written, by what its end says. Claude Code and Codex
/// also count for each model, and there Claude Code includes its subagents.
pub(crate) fn tokens_of_turn(end: &Value) -> Option<u64> {
    let count = |counts: &Value| counts["totalTokens"].as_u64();
    let models = end
        .pointer("/_meta/quota/model_usage")
        .and_then(Value::as_array);
    let of_models = models.map(|models| {
        let counts = models
            .iter()
            .filter_map(|model| count(&model["token_count"]));
        counts.fold(0, u64::saturating_add)
    });
    count(&end["usage"])
        .max(of_models)
        .filter(|tokens| *tokens > 0)
}

/// Whether an error says in words that no usage is left. This is the last
/// resort, for agents whose protocol has no error for it.
pub(crate) fn means_used_up(error: &str) -> bool {
    const PHRASES: [&str; 8] = [
        "usage limit",
        "quota exceeded",
        "insufficient_quota",
        "insufficient balance",
        "insufficient credits",
        "out of credits",
        "spend cap",
        "free usage exceeded",
    ];
    let error = error.to_lowercase();
    PHRASES.iter().any(|phrase| error.contains(phrase))
}
