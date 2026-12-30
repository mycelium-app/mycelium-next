use gpui_kit::component::Icon;
use swarm_protocol::id::AgentId;

macro_rules! icons {
    ($($name:ident = $file:literal),+ $(,)?) => {
        $(pub const $name: &[u8] = include_bytes!(concat!("../icons/", $file, ".svg"));)+
    };
}

icons! {
    ADD = "add",
    ALL_GROUPS = "all_groups",
    BACK = "back",
    BELL = "bell",
    BRANCH = "branch",
    CLOSE = "close",
    DELETE = "delete",
    DONE = "done",
    DOWN = "down",
    FAILED = "failed",
    FLAG = "flag",
    GROUPS = "groups",
    HISTORY = "history",
    LEAF = "leaf",
    MENU = "menu",
    MORE = "more",
    MOVE_ROUTE = "move_route",
    NEEDS_YOU = "needs_you",
    NOTEBOOK = "notebook",
    OPEN_PANEL = "open_panel",
    PAUSE = "pause",
    PLAY = "play",
    PROJECT = "project",
    RIGHT = "right",
    ROCKET = "rocket",
    RUN_NOW = "run_now",
    SEND = "send",
    SERVER = "server",
    SWARM = "swarm",
    USAGE = "usage",
    WARNING = "warning",
}

const OF_AGENTS: [&[u8]; 6] = [ROCKET, FLAG, BRANCH, SERVER, NOTEBOOK, LEAF];

pub fn icon(picture: &[u8]) -> Icon {
    Icon::default().data(picture)
}

/// The same one for an agent everywhere and always.
pub fn of_agent(agent: AgentId) -> Icon {
    let sum: usize = agent.to_string().bytes().map(usize::from).sum();
    icon(OF_AGENTS[sum % OF_AGENTS.len()])
}
