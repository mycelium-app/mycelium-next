use std::fmt;

use runtime_protocol::id::{CommandSetId, GroupId, MachineId, PolicyId, RouteId};

/// Why something is not allowed, for a person to read.
#[derive(Clone, Debug, PartialEq, Eq, thiserror::Error)]
pub enum Refusal {
    #[error("{0} does not exist")]
    Missing(Setting),
    #[error("{0} was saved by a newer version of Mycelium Runtime. Update this machine")]
    Unreadable(Setting),
    #[error("This group does not allow machine {0}")]
    MachineNotAllowed(MachineId),
    #[error("Machine {0} cannot run chats")]
    CannotRunChats(MachineId),
    #[error("Machine {0} is not a control plane node")]
    NotControlPlane(MachineId),
    #[error("Settings cannot be changed from machine {0}")]
    CannotChangeSettings(MachineId),
    #[error("At least one machine must be able to change settings")]
    NobodyCanChangeSettings,
    #[error("Machine {0} does not run this chat")]
    NotTheOwner(MachineId),
    #[error("Another machine has taken over this chat since")]
    WrongTerm,
    #[error("This group does not allow route {0}")]
    RouteNotAllowed(RouteId),
    #[error("This group has no default route. Choose a route")]
    NoDefaultRoute,
    #[error("The default route of {0} is not one of its routes")]
    DefaultRouteNotAllowed(Setting),
    #[error("The route does not include this harness and model")]
    NotInRoute,
    #[error("None of this group's routes use this model on this account")]
    ModelNotAllowed,
    #[error("That group does not let this chat read its transcripts")]
    TranscriptsClosed,
    #[error("The policy does not let a chat choose this value for {0}")]
    LimitNotOffered(&'static str),
    #[error("This chat has no policy, so web search is the only limit to choose")]
    NoPolicy,
    #[error(
        "Settings cannot be changed from this machine, so it can only change or keep a chat's own policy if the chat runs on this machine only"
    )]
    PolicyNeedsThisMachine,
    #[error(
        "This chat's policy was chosen on a machine that can change settings. Make this change on such a machine"
    )]
    PolicyProtected,
    #[error("{first} and {second} both have rules for `{command}` in {policy}. Remove one")]
    CommandInTwoSets {
        policy: Setting,
        command: String,
        first: Setting,
        second: Setting,
    },
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Setting {
    Machine(MachineId),
    Group(Option<GroupId>),
    Route(RouteId),
    Policy(PolicyId),
    CommandSet(CommandSetId),
}

impl fmt::Display for Setting {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Machine(id) => write!(formatter, "Machine {id}"),
            Self::Group(Some(id)) => write!(formatter, "Group {id}"),
            Self::Group(None) => write!(formatter, "No Group"),
            Self::Route(id) => write!(formatter, "Route {id}"),
            Self::Policy(id) => write!(formatter, "Policy {id}"),
            Self::CommandSet(id) => write!(formatter, "Rule set {id}"),
        }
    }
}
