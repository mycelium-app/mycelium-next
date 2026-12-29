//! Writes the file that later versions have to open. Run it with the version
//! the file is named after, and keep what it wrote in `tests/older`.
#![allow(clippy::unwrap_used)]

mod network;

use std::{collections::BTreeMap, env, path::PathBuf};

use network::{ATLAS, anyone, group, id, machine};
use runtime_ledger::{Ledger, LedgerKey, NewChat};
use runtime_protocol::{
    id::ChatId,
    settings::{Role, SettingId},
};

#[tokio::test(start_paused = true)]
#[ignore = "writes the file that OLDER_FILE names"]
async fn write_older_file() {
    let path = PathBuf::from(env::var_os("OLDER_FILE").unwrap());
    let settings = BTreeMap::from([
        (SettingId::Machine(id(ATLAS)), machine(Role::ControlPlane)),
        (SettingId::Group(None), group(true)),
    ]);
    let key = LedgerKey::from_bytes([7; 32]);
    let (ledger, _delivery) = Ledger::create(id(ATLAS), settings, key, &path)
        .await
        .unwrap();
    ledger
        .set_secret("secret", None, Some("kept"))
        .await
        .unwrap();
    ledger
        .create_chat(ChatId::generate(), &NewChat::default(), &id(ATLAS), anyone)
        .await
        .unwrap();
    ledger.close().await.unwrap();
}
