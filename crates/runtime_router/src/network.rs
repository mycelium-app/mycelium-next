use std::collections::{BTreeMap, BTreeSet};

use runtime_protocol::{
    id::{AccountId, HarnessId, MachineId, ModelId},
    settings::{Account, AccountKind, ApiFormat, RouteChoice},
};

use crate::{Obstacle, Placement};

/// What the machines and accounts are like at the moment.
#[derive(Clone, Debug, Default)]
pub struct Network {
    pub machines: BTreeMap<MachineId, MachineState>,
    pub accounts: BTreeMap<AccountId, Account>,
    /// What each account offers with an API key, on every machine. One without a
    /// list may offer any model.
    pub models: BTreeMap<AccountId, BTreeSet<ModelId>>,
    /// Accounts whose API key the provider refused.
    pub refused_keys: BTreeSet<AccountId>,
    /// Every chat with a turn in progress, except the one being placed.
    pub running: Vec<RunningChat>,
}

#[derive(Clone, Debug, Default)]
pub struct MachineState {
    pub online: bool,
    pub harnesses: BTreeMap<HarnessId, HarnessState>,
}

/// One harness on one machine.
#[derive(Clone, Debug, Default)]
pub struct HarnessState {
    /// The provider formats it accepts.
    pub formats: BTreeSet<ApiFormat>,
    pub signed_in: BTreeSet<AccountId>,
    /// What each account offers here. One without a list may offer any model.
    pub models: BTreeMap<AccountId, BTreeSet<ModelId>>,
    /// What the agent refused here although nothing said it would.
    pub refused_models: BTreeSet<(AccountId, ModelId)>,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct RunningChat {
    pub machine: MachineId,
    pub account: AccountId,
}

impl Network {
    /// What no machine can change comes first, so that nobody signs in or starts
    /// a machine for nothing.
    pub(crate) fn check(&self, placement: &Placement) -> Result<(), Obstacle> {
        let RouteChoice {
            harness,
            model,
            account: account_id,
            ..
        } = &placement.choice;
        let account = self
            .accounts
            .get(account_id)
            .ok_or(Obstacle::AccountMissing)?;
        if self.refused_keys.contains(account_id) {
            return Err(Obstacle::KeyRefused);
        }

        let offered = self
            .models
            .get(account_id)
            .is_none_or(|models| models.contains(model));
        if !offered {
            return Err(Obstacle::ModelNotOffered);
        }

        let machine = self
            .machines
            .get(&placement.machine)
            .filter(|machine| machine.online)
            .ok_or(Obstacle::MachineOffline)?;
        let state = machine
            .harnesses
            .get(harness)
            .ok_or(Obstacle::HarnessMissing)?;
        match &account.kind {
            AccountKind::Subscription { harness: plan } | AccountKind::Free { harness: plan }
                if plan != harness =>
            {
                return Err(Obstacle::AccountNotAccepted);
            }
            AccountKind::Subscription { .. } | AccountKind::Free { .. }
                if !state.signed_in.contains(account_id) =>
            {
                return Err(Obstacle::SignedOut);
            }
            AccountKind::ApiKey { formats, .. } if formats.is_disjoint(&state.formats) => {
                return Err(Obstacle::AccountNotAccepted);
            }
            _ => {}
        }

        let offered_here = state
            .models
            .get(account_id)
            .is_none_or(|models| models.contains(model));
        let refused_here = state.refused_models.contains(&(*account_id, model.clone()));
        if !offered_here || refused_here {
            return Err(Obstacle::ModelNotOffered);
        }

        Ok(())
    }

    pub(crate) fn chats_on_account(&self, account: AccountId) -> usize {
        self.running
            .iter()
            .filter(|chat| chat.account == account)
            .count()
    }

    pub(crate) fn chats_on_machine(&self, machine: &MachineId) -> usize {
        self.running
            .iter()
            .filter(|chat| chat.machine == *machine)
            .count()
    }
}
