//! What a person set for the agents of the network. It counts from the next time
//! that an agent starts.

use runtime_harness::{
    harness::Harness,
    settings::{Usable, check, list, usable},
};
use runtime_protocol::{
    command::{CommandError, ErrorReason},
    harness::{HarnessSettingList, HarnessSettings},
    id::HarnessId,
    raw::RawJson,
    settings::SettingId,
};

use crate::{network::Network, refusal::refusal};

impl Network {
    pub fn harness_settings(&self, harness: Harness) -> Usable {
        usable_settings(&self.settings().unwrap_or_default(), harness)
    }
}

/// What can be used of the settings for all agents and of those for this one.
pub fn usable_settings(settings: &[(SettingId, RawJson)], harness: Harness) -> Usable {
    let saved = |wanted: Option<HarnessId>| {
        let wanted = SettingId::Harness(wanted);
        let found = settings.iter().find(|(id, _)| *id == wanted);
        found.map(|(_, value)| value)
    };
    let own = saved(Some(HarnessId::new(harness.id())));
    usable(harness, saved(None), own)
}

/// Why no agent of this kind may start with these settings.
pub fn cannot_start(settings: &[(SettingId, RawJson)], harness: Harness) -> Option<String> {
    let prevents = usable_settings(settings, harness).prevents;
    (!prevents.is_empty()).then(|| prevents.join(". "))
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

/// What can be set for an agent. Only Vibe is asked what the version installed here has.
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
