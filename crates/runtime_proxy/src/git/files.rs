//! Where files of LFS are. See `docs/api/batch.md` of Git LFS.

use std::{
    collections::BTreeMap,
    sync::{Arc, Mutex, PoisonError},
    time::Duration,
};

use reqwest::Url;
use runtime_protocol::git::GitRef;
use runtime_proxy::messages::git::{Files, Request, Session};
use serde::{Deserialize, Serialize};
use serde_json::Value;
use tokio::time::Instant;

use super::packets::{self, Unreadable};

#[derive(Serialize, Deserialize)]
struct Search {
    operation: Operation,
    #[serde(skip_deserializing)]
    transfers: [&'static str; 1],
    #[serde(rename = "ref", skip_serializing_if = "Option::is_none")]
    reference: Option<Reference>,
    objects: Vec<File>,
}

#[derive(Serialize, Deserialize)]
struct Reference {
    name: String,
}

#[derive(Clone, Copy, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
enum Operation {
    Download,
    Upload,
}

#[derive(Serialize, Deserialize)]
struct File {
    oid: String,
    size: u64,
}

/// What is asked for the files of a request, and the request written anew. The Git server
/// could read what the agent wrote in another way than this proxy.
pub fn searched(sent: &[u8]) -> Result<(Request, Vec<u8>), Unreadable> {
    let mut search: Search = serde_json::from_slice(sent).map_err(|_| Unreadable)?;
    search.transfers = ["basic"];
    let sizes = search.objects.iter().map(|file| file.size);
    let files = Files {
        count: search.objects.len() as u64,
        bytes: Some(sizes.fold(0, u64::saturating_add)),
    };
    let reference = search
        .reference
        .as_ref()
        .map(|reference| packets::named(&reference.name))
        .transpose()?;
    let written = serde_json::to_vec(&search).map_err(|_| Unreadable)?;
    let request = match search.operation {
        Operation::Download => Request::DownloadFiles(files),
        Operation::Upload => Request::UploadFiles { files, reference },
    };

    Ok((request, written))
}

/// GitLab repeats the login of the request for each file. It is left out, because this
/// proxy adds it again. `None` if a file could only be had without encryption.
pub fn without_login(answer: &[u8], server: &Url) -> Result<Option<Vec<u8>>, Unreadable> {
    let mut answer: Value = serde_json::from_slice(answer).map_err(|_| Unreadable)?;
    let files = answer.get_mut("objects").and_then(Value::as_array_mut);
    for file in files.into_iter().flatten() {
        let actions = file.get_mut("actions").and_then(Value::as_object_mut);
        for action in actions.into_iter().flat_map(|actions| actions.values_mut()) {
            let address = action.get("href").and_then(Value::as_str);
            let address = address
                .and_then(|address| Url::parse(address).ok())
                .ok_or(Unreadable)?;
            if address.scheme() != "https" {
                return Ok(None);
            }

            let headers = action.get_mut("header").and_then(Value::as_object_mut);
            if let Some(headers) = headers.filter(|_| address.origin() == server.origin()) {
                headers.retain(|name, _| !name.eq_ignore_ascii_case("authorization"));
            }
        }
    }

    serde_json::to_vec(&answer)
        .map(Some)
        .map_err(|_| Unreadable)
}

/// Whose files, of which repository, and whether they are sent.
#[derive(Clone, PartialEq, Eq, PartialOrd, Ord)]
pub struct Whose {
    pub pass: String,
    pub repository: String,
    pub is_upload: bool,
    /// What an upload is for. Only the request that starts it says so.
    pub reference: Option<GitRef>,
}

struct Running {
    session: Session,
    allowed: bool,
    requests: usize,
    last_used: Instant,
}

/// Git LFS opens many connections for one command, so they are told apart by time.
#[derive(Default)]
pub struct Transfers(Mutex<BTreeMap<Whose, Running>>);

const ENDS_AFTER: Duration = Duration::from_secs(60);

impl Transfers {
    /// The session, and whether the server has allowed a request of it.
    pub fn begin(self: &Arc<Self>, whose: Whose) -> (Session, bool, Transfer) {
        let mut all = self.0.lock().unwrap_or_else(PoisonError::into_inner);
        all.retain(|_, running| running.requests > 0 || running.last_used.elapsed() < ENDS_AFTER);
        let whose = if whose.reference.is_none() {
            all.iter()
                .filter(|(other, _)| {
                    other.pass == whose.pass
                        && other.repository == whose.repository
                        && other.is_upload == whose.is_upload
                })
                .max_by_key(|(_, running)| running.last_used)
                .map_or(whose, |(other, _)| other.clone())
        } else {
            whose
        };
        let running = all.entry(whose.clone()).or_insert_with(|| Running {
            session: new_session(),
            allowed: false,
            requests: 0,
            last_used: Instant::now(),
        });
        running.requests += 1;
        let transfer = Transfer {
            whose,
            all: Arc::clone(self),
        };

        (running.session.clone(), running.allowed, transfer)
    }
}

/// Keeps its session for as long as it lasts.
pub struct Transfer {
    whose: Whose,
    all: Arc<Transfers>,
}

impl Transfer {
    pub fn allow(&self) {
        let mut all = self.all.0.lock().unwrap_or_else(PoisonError::into_inner);
        if let Some(running) = all.get_mut(&self.whose) {
            running.allowed = true;
        }
    }
}

impl Drop for Transfer {
    fn drop(&mut self) {
        let mut all = self.all.0.lock().unwrap_or_else(PoisonError::into_inner);
        let Some(running) = all.get_mut(&self.whose) else {
            return;
        };
        running.requests -= 1;
        running.last_used = Instant::now();
        if running.requests == 0 && !running.allowed {
            all.remove(&self.whose);
        }
    }
}

pub fn new_session() -> Session {
    let bytes: [u8; 16] = std::array::from_fn(|_| fastrand::u8(..));

    Session(bytes.iter().map(|byte| format!("{byte:02x}")).collect())
}

#[cfg(test)]
mod tests {
    #![allow(clippy::unwrap_used)]

    use serde_json::json;

    use super::*;

    #[test]
    fn a_login_is_left_out_for_the_git_server_only() {
        let action = |address: &str| json!({ "href": address, "header": { "Authorization": "Basic made-up", "X": "1" } });
        let answer = json!({ "objects": [{ "actions": {
            "upload": action("https://git.example.com/file"),
            "verify": action("https://files.example.org/file"),
        } }] });
        let server = Url::parse("https://git.example.com/studio").unwrap();
        let clean = without_login(answer.to_string().as_bytes(), &server);
        let clean: Value = serde_json::from_slice(&clean.unwrap().unwrap()).unwrap();
        let actions = &clean["objects"][0]["actions"];
        assert_eq!(actions["upload"]["header"], json!({ "X": "1" }));
        assert_eq!(actions["verify"], action("https://files.example.org/file"));
    }

    #[test]
    fn a_file_without_encryption_is_refused() {
        let answer = json!({ "objects": [{ "actions": {
            "download": { "href": "http://git.example.com/file" }
        } }] });
        let server = Url::parse("https://git.example.com").unwrap();
        assert_eq!(
            without_login(answer.to_string().as_bytes(), &server),
            Ok(None)
        );
    }

    #[test]
    fn a_search_reaches_the_git_server_as_it_was_read() {
        let id = "a1".repeat(32);
        let sent = json!({
            "operation": "download",
            "Operation": "upload",
            "transfers": ["other"],
            "x": "&operation=upload",
            "objects": [{ "oid": id, "size": 12, "extra": 1 }],
        });
        let (request, written) = searched(sent.to_string().as_bytes()).unwrap();
        let files = Files {
            count: 1,
            bytes: Some(12),
        };
        assert_eq!(request, Request::DownloadFiles(files));
        let written: Value = serde_json::from_slice(&written).unwrap();
        assert_eq!(
            written,
            json!({
                "operation": "download",
                "transfers": ["basic"],
                "objects": [{ "oid": id, "size": 12 }],
            })
        );
        let twice = br#"{"operation":"download","operation":"upload","objects":[]}"#;
        assert_eq!(searched(twice), Err(Unreadable));
    }

    #[tokio::test]
    async fn a_yes_to_the_files_of_one_branch_says_nothing_of_another() {
        let transfers = Arc::new(Transfers::default());
        let whose = |reference: Option<&str>| Whose {
            pass: "made-up".to_owned(),
            repository: "https://git.example.com/sam/harvest".to_owned(),
            is_upload: true,
            reference: reference.map(|name| GitRef::Branch(name.to_owned())),
        };
        let (main, _, transfer) = transfers.begin(whose(Some("main")));
        transfer.allow();
        let (file, allowed, _) = transfers.begin(whose(None));
        assert_eq!((file, allowed), (main.clone(), true));
        let (next, allowed, _) = transfers.begin(whose(Some("next")));
        assert_ne!(next, main);
        assert_eq!(transfers.0.lock().unwrap().len(), 1);
        assert!(!allowed);
    }

    #[tokio::test(start_paused = true)]
    async fn a_session_ends_a_minute_after_its_last_file() {
        let transfers = Arc::new(Transfers::default());
        let whose = Whose {
            pass: "made-up".to_owned(),
            repository: "https://git.example.com/sam/harvest".to_owned(),
            is_upload: true,
            reference: None,
        };
        let (first, allowed, transfer) = transfers.begin(whose.clone());
        assert!(!allowed);
        transfer.allow();
        tokio::time::advance(ENDS_AFTER * 60).await;
        let (second, allowed, _) = transfers.begin(whose.clone());
        assert_eq!((&second, allowed), (&first, true));

        drop(transfer);
        tokio::time::advance(ENDS_AFTER).await;
        let (third, allowed, _) = transfers.begin(whose);
        assert_ne!(third, first);
        assert!(!allowed);
    }
}
