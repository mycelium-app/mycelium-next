use std::{error::Error as _, path::Path, time::Duration};

use reqwest::{Client, Response};
use sha2::{Digest, Sha256};
use tokio::{fs::File, io::AsyncWriteExt, time::sleep};

use crate::{Error, Result};

const CONNECT_WITHIN: Duration = Duration::from_secs(30);
const NEXT_BYTES_WITHIN: Duration = Duration::from_secs(60);
const TRY_AGAIN_AFTER: [Duration; 2] = [Duration::from_secs(5), Duration::from_secs(30)];

pub async fn text(address: &str) -> Result<String> {
    let mut waits = TRY_AGAIN_AFTER.into_iter();
    loop {
        let text = async { get(address).await?.text().await };
        match (text.await, waits.next()) {
            (Ok(text), _) => return Ok(text),
            (Err(error), Some(wait)) if is_worth_another_try(&error) => {
                sleep(wait).await;
            }
            (Err(error), _) => return Err(failed(address, error)),
        }
    }
}

/// Saves what is at `address`, if it has this SHA-256.
pub async fn file(address: &str, sha256: &str, to: &Path) -> Result<()> {
    let mut waits = TRY_AGAIN_AFTER.into_iter();
    let digest = loop {
        match (save(address, to).await?, waits.next()) {
            (Ok(digest), _) => break digest,
            (Err(error), Some(wait)) if is_worth_another_try(&error) => {
                sleep(wait).await;
            }
            (Err(error), _) => return Err(failed(address, error)),
        }
    };
    if !digest.eq_ignore_ascii_case(sha256) {
        let name = address.rsplit('/').next().unwrap_or(address);
        return Err(Error::Checksum(name.to_owned()));
    }

    Ok(())
}

async fn save(address: &str, to: &Path) -> Result<reqwest::Result<String>> {
    let mut response = match get(address).await {
        Ok(response) => response,
        Err(error) => return Ok(Err(error)),
    };
    let mut file = File::create(to).await?;
    let mut digest = Sha256::new();
    loop {
        match response.chunk().await {
            Ok(Some(bytes)) => {
                digest.update(&bytes);
                file.write_all(&bytes).await?;
            }
            Ok(None) => break,
            Err(error) => return Ok(Err(error)),
        }
    }

    file.flush().await?;
    file.sync_all().await?;
    Ok(Ok(hex(digest)))
}

pub fn hex(digest: Sha256) -> String {
    let digest = digest.finalize();
    digest.iter().map(|byte| format!("{byte:02x}")).collect()
}

async fn get(address: &str) -> reqwest::Result<Response> {
    let client = Client::builder()
        .connect_timeout(CONNECT_WITHIN)
        .read_timeout(NEXT_BYTES_WITHIN)
        .build()?;
    client.get(address).send().await?.error_for_status()
}

fn is_worth_another_try(error: &reqwest::Error) -> bool {
    !error.is_builder()
        && !error
            .status()
            .is_some_and(|status| status.is_client_error())
}

fn failed(address: &str, error: reqwest::Error) -> Error {
    let error = error.without_url();
    let mut reason = error.to_string();
    let mut cause = error.source();
    while let Some(deeper) = cause {
        reason = format!("{reason}: {deeper}");
        cause = deeper.source();
    }

    Error::Download {
        address: address.to_owned(),
        reason,
    }
}
