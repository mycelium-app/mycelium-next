//! What a person set for the agents of the network. It counts from the next time
//! that an agent starts.

use runtime_harness::{
    harness::Harness,
    settings::{check, list},
};
use runtime_protocol::{
    command::{CommandError, ErrorReason},
    harness::{HarnessSettingList, HarnessSettings, MainSettings},
    id::HarnessId,
    raw::RawJson,
    settings::SettingId,
};

use crate::{network::Network, refusal::refusal};

impl Network {
    /// Those shared by all agents, and those of this one.
    pub fn harness_settings(
        &self,
        harness: Harness,
    ) -> Result<(MainSettings, HarnessSettings), CommandError> {
        let settings = self.settings().unwrap_or_default();
        let read = |wanted: Option<HarnessId>| {
            let wanted = SettingId::Harness(wanted);
            let found = settings.iter().find(|(id, _)| *id == wanted);
            found.map_or_else(|| Ok(HarnessSettings::default()), |(_, value)| read(value))
        };
        let shared = read(None)?.main;
        Ok((shared, read(Some(HarnessId::new(harness.id())))?))
    }
}

/// Refuses what no agent could be started with. `None` is shared by all agents.
pub fn check_harness_settings(
    harness: Option<&HarnessId>,
    settings: &RawJson,
) -> Result<(), CommandError> {
    let settings = read(settings)?;
    let Some(harness) = harness else {
        let is_shared = settings.own.is_empty();
        return is_shared.then_some(()).ok_or_else(|| {
            invalid("The settings for all agents can hold only what every agent has. Put the others under one agent")
        });
    };
    check(known(harness)?, &settings).map_err(|error| invalid(error.to_string()))
}

/// What can be set for the version that is installed here.
pub async fn list_harness_settings(harness: HarnessId) -> Result<HarnessSettingList, CommandError> {
    Ok(list(known(&harness)?, None).await)
}

fn known(harness: &HarnessId) -> Result<Harness, CommandError> {
    let known = Harness::from_id(harness);
    known.ok_or_else(|| invalid(format!("Mycelium Runtime has no agent called {harness}")))
}

fn read(settings: &RawJson) -> Result<HarnessSettings, CommandError> {
    let read = settings.read();
    read.map_err(|error| invalid(format!("The settings of an agent cannot be read: {error}")))
}

fn invalid(reason: impl Into<String>) -> CommandError {
    refusal(ErrorReason::InvalidRequest, reason)
}
