//! What a client learns about accounts, their logins and the models they offer.

use serde::{Deserialize, Serialize};

use crate::{
    id::{AccountId, HarnessId, MachineId, ModelId, RouteId, Timestamp},
    mcp::Secret,
    settings::RouteChoice,
    usage::UsageWindow,
};

/// One place where a harness keeps a login.
#[derive(Clone, Debug, PartialEq, Eq, Hash, PartialOrd, Ord, Serialize, Deserialize)]
pub struct Login {
    /// `None` is the machine of the server that is asked.
    pub machine: Option<MachineId>,
    pub harness: HarnessId,
    /// `None` is the harness's own login.
    pub account: Option<AccountId>,
    /// The login of chats with a policy, which is separate from the one of other
    /// chats.
    pub sandboxed: bool,
}

/// What happens while a person signs in. It is never stored, because it can hold
/// a code that works once.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum SignInEvent {
    /// Open this page in any browser. Follows the output it was found in.
    Page(SignInPage),
    /// What the harness wrote to its terminal, with its control codes.
    Output(Secret),
    Finished,
    /// The text is for a person to read.
    Failed(String),
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct SignInPage {
    pub address: Secret,
    /// To be entered on the page.
    pub code: Option<Secret>,
    /// The page ends with a code to send back as input.
    pub gives_code: bool,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct AccountStatus {
    pub account: AccountId,
    /// Empty for an API key and for free models.
    pub logins: Vec<LoginStatus>,
    /// `None` until a request was made with the key, or it was checked.
    pub key_works: Option<bool>,
    /// The newest reading of any machine. Empty if there is none.
    pub usage: Vec<UsageWindow>,
    pub usage_read_at: Option<Timestamp>,
    /// Only for an API key.
    pub spending: Option<Spending>,
    /// What went through Runtime this month, also if `spending` is about the key's own
    /// limit. `None` for an account without known prices, which can have no
    /// [`monthly_limit`](crate::settings::Account::monthly_limit).
    #[serde(default)]
    pub through_runtime: Option<MonthSpending>,
    /// What the provider says is left to spend, in millionths of a US dollar. `None`
    /// if it does not tell this key.
    pub credits_left: Option<u64>,
}

/// What all control plane nodes together let through in a calendar month in UTC, at the
/// prices in the list of models. Requests without a known price are left out.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct MonthSpending {
    /// In millionths of a US dollar.
    pub used: u64,
    pub since: Timestamp,
    pub resets_at: Timestamp,
}

/// Amounts are in millionths of a US dollar.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Spending {
    /// What the provider says about the key.
    OfLimit {
        used: u64,
        limit: u64,
        resets_at: Option<Timestamp>,
    },
    /// What went through Runtime, at the prices in the list of models. Requests
    /// without a known price are left out.
    ThroughRuntime { used: u64, since: Timestamp },
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct LoginStatus {
    pub machine: MachineId,
    pub sandboxed: bool,
    pub state: LoginState,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum LoginState {
    SignedIn,
    /// Signed in with the login that the harness itself has on the machine. It may
    /// belong to another account.
    HarnessLogin,
    /// Never signed in, or signed out by a person.
    SignedOut,
    /// It was signed in on the machine, and no person signed it out.
    Expired,
    /// The machine lacks the harness.
    NotInstalled,
    /// The machine has not reported yet.
    Unknown,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct AccountModels {
    pub account: AccountId,
    /// Those that can use this account.
    pub harnesses: Vec<HarnessId>,
    /// `None` if there is no list, so that a person has to enter a model's ID.
    pub models: Option<Vec<OfferedModel>>,
    /// The account can have more models than the list says, so a person may enter
    /// the ID of one.
    pub may_have_more: bool,
    pub read_at: Option<Timestamp>,
}

/// The models an account offers, as the ledger keeps them.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct ModelList {
    pub models: Vec<OfferedModel>,
    pub read_at: Timestamp,
}

/// What is not known is `None`.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct OfferedModel {
    pub model: ModelId,
    pub name: String,
    pub context_tokens: Option<u64>,
    /// In millionths of a US dollar, for a million tokens.
    pub input_price: Option<u64>,
    pub output_price: Option<u64>,
    pub can_use_tools: Option<bool>,
    /// As the harness names them. Empty if it offers no choice.
    pub efforts: Vec<String>,
    /// The account offered it before, and its latest list lacks it. It can still
    /// work.
    #[serde(default)]
    pub is_unconfirmed: bool,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct RouteStatus {
    pub route: RouteId,
    pub choices: Vec<ChoiceStatus>,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct ChoiceStatus {
    pub choice: RouteChoice,
    pub state: ChoiceState,
    /// Which chats the state is for, if the others that may use the route have a better
    /// one: `true` is those in a sandbox. `None` if it is for all of them.
    pub sandboxed: Option<bool>,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum ChoiceState {
    /// A chat has a turn on it at the moment.
    InUse,
    Available,
    /// Chats try it, although the account's list of models lacks it.
    NotConfirmed,
    /// Chats leave it before it is used up, as the handover setting says.
    NearLimit,
    UsedUp,
    /// The account is signed out on every machine that is online and has the
    /// harness, or its key was refused.
    SignedOut,
    /// The account's list of models no longer has it.
    NoLongerOffered,
    /// No machine that is online has the harness, or the harness cannot use this
    /// account.
    NoMachine,
}
