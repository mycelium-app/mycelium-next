//! What each account's requests used, and whether its key works.

use std::{
    collections::HashMap,
    fs::{DirBuilder, OpenOptions, read},
    io::{self, ErrorKind, Write},
    os::unix::fs::{DirBuilderExt, OpenOptionsExt},
    path::{Path, PathBuf},
    sync::{Mutex, PoisonError},
};

use hyper::StatusCode;
use jiff::{Timestamp as Instant, tz::TimeZone};
use reqwest::Client;
use runtime_protocol::{
    account::Spending,
    id::{AccountId, ModelId, Timestamp},
};
use runtime_proxy::messages::{KeyState, Provider};
use serde::{Deserialize, Serialize};
use tokio::{join, task::spawn_blocking};

use crate::{
    offered::Prices,
    provider::{self, CallError},
};

/// One request. It is priced only when somebody asks, because the prices may not
/// be known before.
#[derive(Debug, Serialize, Deserialize)]
pub struct Spent {
    /// Names of the model that answered, the best one first.
    pub models: Vec<ModelId>,
    /// Without those that were cached or written to the cache.
    pub input: u64,
    pub cached: u64,
    pub written: u64,
    pub output: u64,
    /// What the provider says it cost.
    pub dollars: Option<f64>,
}

impl Spent {
    fn cost(&self, prices: &HashMap<ModelId, Prices>) -> Option<f64> {
        self.dollars.or_else(|| {
            let prices = self.models.iter().find_map(|model| prices.get(model))?;

            prices.cost(self)
        })
    }
}

/// One file for each account and month, with a line for each request. Lines are
/// only added, so that an old proxy and a new one can do so at the same time.
pub struct Book {
    folder: PathBuf,
    /// The last answer to each account's key.
    answers: Mutex<HashMap<AccountId, (Provider, bool)>>,
}

impl Book {
    pub fn open(folder: PathBuf) -> io::Result<Self> {
        DirBuilder::new()
            .recursive(true)
            .mode(0o700)
            .create(&folder)?;

        Ok(Self {
            folder,
            answers: Mutex::default(),
        })
    }

    /// Only a 401 is surely about the key.
    pub fn answered(&self, account: AccountId, provider: Provider, status: StatusCode) {
        if status.is_success() || status == StatusCode::UNAUTHORIZED {
            let mut answers = self.answers.lock().unwrap_or_else(PoisonError::into_inner);
            answers.insert(account, (provider, status.is_success()));
        }
    }

    pub fn count(&self, account: AccountId, spent: &Spent) {
        let file = Month::now().file(&self.folder, account);
        if let Err(error) = add_line(&file, spent) {
            eprintln!("What a request used could not be written down: {error}");
        }
    }

    pub async fn read_key(
        &self,
        client: &Client,
        account: AccountId,
        provider: &Provider,
    ) -> Result<KeyState, CallError> {
        let (about, credits_left) = join!(
            provider::ask_about_key(client, provider),
            provider::credits_left(client, provider),
        );
        let about = about?;
        if let Some(about) = &about
            && about.limit.is_some()
        {
            return Ok(KeyState {
                works: Some(about.works),
                spending: about.limit.clone(),
                credits_left,
            });
        }

        let month = Month::now();
        let file = month.file(&self.folder, account);
        let requests = spawn_blocking(move || requests(&file)).await;
        let requests = requests.map_err(io::Error::from)??;
        let mut prices = HashMap::new();
        if requests.is_empty() || requests.iter().any(|spent| spent.dollars.is_none()) {
            match provider::list_prices(client, provider).await {
                Ok(list) => prices = list,
                Err(CallError::Status(401)) => {
                    self.answered(account, provider.clone(), StatusCode::UNAUTHORIZED);
                }
                Err(_) => {}
            }
        }

        let costs: Vec<f64> = requests
            .iter()
            .filter_map(|spent| spent.cost(&prices))
            .collect();
        let has_prices = prices.values().any(|prices| prices.input.is_some());
        let is_known = if requests.is_empty() {
            has_prices
        } else {
            !costs.is_empty()
        };
        let answers = self.answers.lock().unwrap_or_else(PoisonError::into_inner);
        let last = answers.get(&account).filter(|(used, _)| used == provider);

        Ok(KeyState {
            works: about.map(|about| about.works).or(last.map(|last| last.1)),
            spending: is_known.then(|| Spending::ThroughRuntime {
                used: millionths(costs.iter().sum()),
                since: month.start,
            }),
            credits_left,
        })
    }
}

pub fn millionths(dollars: f64) -> u64 {
    (dollars * 1e6).round() as u64
}

fn add_line(file: &Path, spent: &Spent) -> io::Result<()> {
    // The line before may have been cut off.
    let line = format!("\n{}\n", serde_json::to_string(spent)?);
    let mut file = OpenOptions::new()
        .append(true)
        .create(true)
        .mode(0o600)
        .open(file)?;

    file.write_all(line.as_bytes())
}

/// A line that a crash cut off is skipped.
fn requests(file: &Path) -> io::Result<Vec<Spent>> {
    let lines = match read(file) {
        Err(error) if error.kind() == ErrorKind::NotFound => return Ok(Vec::new()),
        lines => lines?,
    };

    Ok(lines
        .split(|byte| *byte == b'\n')
        .filter_map(|line| serde_json::from_slice(line).ok())
        .collect())
}

/// A calendar month in UTC.
struct Month {
    name: String,
    start: Timestamp,
}

impl Month {
    fn now() -> Self {
        Self::of(Instant::now())
    }

    fn of(instant: Instant) -> Self {
        let now = instant.to_zoned_datetime(TimeZone::UTC);
        let first = now.date().first_of_month();
        let start = TimeZone::UTC.to_timestamp(first.into()).unwrap_or(instant);

        Self {
            name: first.strftime("%Y-%m").to_string(),
            start: Timestamp(start.as_millisecond().unsigned_abs()),
        }
    }

    fn file(&self, folder: &Path, account: AccountId) -> PathBuf {
        folder.join(format!("{account}-{}.jsonl", self.name))
    }
}

#[cfg(test)]
mod tests {
    #![allow(clippy::unwrap_used)]

    use super::*;

    #[test]
    fn a_month_starts_and_ends_in_utc() {
        for (instant, name, start) in [
            ("2026-12-31T23:59:59Z", "2026-12", "2026-12-01T00:00:00Z"),
            ("2027-01-01T00:00:00Z", "2027-01", "2027-01-01T00:00:00Z"),
            (
                "2027-01-01T01:00:00+02:00",
                "2026-12",
                "2026-12-01T00:00:00Z",
            ),
        ] {
            let month = Month::of(instant.parse().unwrap());

            let start: Instant = start.parse().unwrap();
            assert_eq!(month.name, name);
            assert_eq!(month.start.0, start.as_millisecond().unsigned_abs());
        }
    }

    #[test]
    fn a_line_that_was_cut_off_loses_only_itself() {
        let folder = tempfile::tempdir().unwrap();
        let file = folder.path().join("requests");
        let spent = Spent {
            models: vec![ModelId::new("small")],
            input: 1,
            cached: 0,
            written: 0,
            output: 2,
            dollars: None,
        };
        add_line(&file, &spent).unwrap();
        let mut cut_off = OpenOptions::new().append(true).open(&file).unwrap();
        cut_off.write_all(br#"{"models":["sm"#).unwrap();
        add_line(&file, &spent).unwrap();

        assert_eq!(requests(&file).unwrap().len(), 2);
    }
}
