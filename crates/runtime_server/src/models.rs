//! Which models each account offers. The lists are in the ledger, so that a
//! route can be edited while the machine with the login is offline.

use std::collections::BTreeSet;

use runtime_harness::{harness::Harness, inspect::offered_models};
use runtime_protocol::{
    account::{AccountModels, Login, ModelList, OfferedModel},
    command::{CommandError, ErrorReason},
    id::{AccountId, HarnessId, MachineId},
    settings::AccountKind,
};
use runtime_proxy::messages::{Command, Reply};

use crate::{
    chats::Chats,
    clock::now,
    logins::{IfNotMoved, turn},
    refusal::refusal,
    sign_in::unusable_login,
};

impl Chats {
    pub async fn models(
        &self,
        account: AccountId,
        refresh: bool,
    ) -> Result<AccountModels, CommandError> {
        let harnesses = self.harnesses_for(account)?;
        let saved = self.network().model_list(account);
        let is_first_list = saved.is_none() && self.network().is_free(account);
        let list = if refresh || is_first_list {
            Some(self.refresh_models(account).await?)
        } else {
            saved
        };
        let (models, read_at) = list.map(|list| (list.models, list.read_at)).unzip();
        Ok(AccountModels {
            account,
            harnesses,
            models,
            may_have_more: self.network().may_have_more_models(account)?,
            read_at,
        })
    }

    /// Reads the list where the account can be used, and has the control plane
    /// keep it.
    pub async fn refresh_models(&self, account: AccountId) -> Result<ModelList, CommandError> {
        let network = self.network();
        let mut models = match self.read_models_here(account).await? {
            Some(models) => models,
            None => network.read_models_elsewhere(account).await?,
        };
        if network.may_have_more_models(account)? {
            let kept = network.model_list(account).map(|list| list.models);
            for model in kept.into_iter().flatten() {
                if models.iter().all(|it| it.model != model.model) {
                    models.push(OfferedModel {
                        is_unconfirmed: true,
                        ..model
                    });
                }
            }
        }

        let list = ModelList {
            models,
            read_at: now(),
        };
        network.keep_models(account, &list).await?;
        Ok(list)
    }

    /// For a person at `from`.
    pub async fn read_models_for(
        &self,
        from: &MachineId,
        account: AccountId,
    ) -> Result<Vec<OfferedModel>, CommandError> {
        self.network().may_read_models(from)?;
        let kind = self.network().account_kind(account)?;
        let models = self.read_models_here(account).await?;
        models.ok_or_else(|| nobody_can_read_them(&kind))
    }

    /// `None` if this machine cannot use the account.
    async fn read_models_here(
        &self,
        account: AccountId,
    ) -> Result<Option<Vec<OfferedModel>>, CommandError> {
        let network = self.network();
        let kind = network.account_kind(account)?;
        if let AccountKind::ApiKey { .. } = kind {
            if !network.is_control_plane() {
                return Ok(None);
            }

            let command = Command::ListModels(network.saved_provider(account)?);
            return match self.setup().proxy.ask(&command).await {
                Ok(Reply::Models(models)) => Ok(Some(models)),
                Ok(Reply::Failed { reason }) => Err(refusal(ErrorReason::Unavailable, reason)),
                Ok(_) | Err(_) => Err(refusal(
                    ErrorReason::Unavailable,
                    "The models could not be read, because runtime_proxy does not answer",
                )),
            };
        }

        let login = match kind {
            AccountKind::Free { harness } => {
                let known = Harness::from_id(&harness);
                let is_installed = known.is_some_and(|it| it.find_program(None).is_ok());
                is_installed.then_some(Login {
                    machine: None,
                    harness,
                    account: Some(account),
                    sandboxed: false,
                })
            }
            _ => network.login_here(account),
        };
        let Some(login) = login else {
            return Ok(None);
        };
        let (_, spec, _place) = self.spec_of(&login, IfNotMoved::TryAgain).await?;
        let _turn = match &spec.login {
            Some(login) => Some(turn(login).await.map_err(unusable_login)?),
            None => None,
        };
        let models = offered_models(&spec).await;
        models.map(Some).ok_or_else(|| {
            refusal(
                ErrorReason::Unavailable,
                "The agent did not say which models it has. Check that it still works, then try again",
            )
        })
    }

    fn harnesses_for(&self, account: AccountId) -> Result<Vec<HarnessId>, CommandError> {
        Ok(match self.network().account_kind(account)? {
            AccountKind::Subscription { harness } | AccountKind::Free { harness } => vec![harness],
            AccountKind::ApiKey { formats, .. } => {
                let speaks_one = |harness: &&Harness| {
                    let spoken: BTreeSet<_> = harness.api_formats().iter().copied().collect();
                    !spoken.is_disjoint(&formats)
                };
                let harnesses = Harness::ALL.iter().filter(speaks_one);
                harnesses.map(|it| HarnessId::new(it.id())).collect()
            }
        })
    }
}

pub fn nobody_can_read_them(kind: &AccountKind) -> CommandError {
    let help = match kind {
        AccountKind::Free { .. } => {
            "OpenCode is not installed on any machine that is online. Install it on one, then try again"
        }
        AccountKind::Subscription { .. } | AccountKind::ApiKey { .. } => {
            "No machine that is online is signed in to this account. Sign in on one, then try again"
        }
    };
    refusal(ErrorReason::Unavailable, help)
}
