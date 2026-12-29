//! What the usage limits of an account are called on screen.

use runtime_protocol::usage::UsageWindow;

const MINUTE: u64 = 60_000;
const HOUR: u64 = 60 * MINUTE;
const DAY: u64 = 24 * HOUR;

/// "5-hour limit", or "Weekly limit for Fable 5.2" if it counts one model.
/// `model` is the name people know that model by, if there is one.
pub fn limit_name(window: &UsageWindow, model: Option<&str>) -> String {
    let limit = match window.length_ms {
        None | Some(0..MINUTE) => {
            let label = window.label.clone();
            label.unwrap_or_else(|| "Usage limit".to_owned())
        }
        Some(DAY) => "Daily limit".to_owned(),
        Some(length) if length == 7 * DAY => "Weekly limit".to_owned(),
        Some(length) if length % DAY == 0 => format!("{}-day limit", length / DAY),
        Some(length) if length % HOUR == 0 => format!("{}-hour limit", length / HOUR),
        Some(length) => format!("{}-minute limit", length / MINUTE),
    };
    if window.model.is_none() {
        return limit;
    }

    format!("{limit} for {}", model.unwrap_or("one model"))
}
