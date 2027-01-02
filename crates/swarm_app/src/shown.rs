use gpui_kit::Context;
use runtime_protocol::id::PromptId;
use swarm_protocol::id::{AgentId, TalkId};

use crate::moment::Filter;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Page {
    Map,
    History,
    Agent(AgentId),
    Talks,
    Talk(TalkId),
    Usage,
    Groups,
}

/// What the window shows. Every part of it can change this.
pub struct Shown {
    pub page: Page,
    /// The groups of the agents and talks to show.
    pub filter: Filter,
    /// The round of the open agent whose conversation shows.
    pub round: Option<PromptId>,
    /// The agent picked on the map, whose duty shows beside it.
    pub picked: Option<AgentId>,
    /// Whether the panel at the side was opened or closed. `None` leaves it to
    /// the width of the window.
    pub panel: Option<bool>,
    /// Whether the list is in front of the page, when only one fits.
    pub list_in_front: bool,
    /// Whether the list has the archived agents, and nothing else.
    pub lists_archived: bool,
}

impl Default for Shown {
    fn default() -> Self {
        Self {
            page: Page::Map,
            filter: None,
            round: None,
            picked: None,
            panel: None,
            list_in_front: false,
            lists_archived: false,
        }
    }
}

impl Shown {
    pub fn go(&mut self, page: Page, cx: &mut Context<Self>) {
        self.page = page;
        self.round = None;
        self.picked = None;
        self.list_in_front = false;
        cx.notify();
    }

    pub fn open_round(&mut self, agent: AgentId, round: PromptId, cx: &mut Context<Self>) {
        self.go(Page::Agent(agent), cx);
        self.round = Some(round);
    }

    pub fn pick(&mut self, agent: Option<AgentId>, cx: &mut Context<Self>) {
        self.picked = agent;
        self.panel = agent.map(|_| true).or(self.panel);
        cx.notify();
    }

    pub fn list_archived(&mut self, archived: bool, cx: &mut Context<Self>) {
        self.lists_archived = archived;
        cx.notify();
    }

    pub fn set_panel(&mut self, open: bool, cx: &mut Context<Self>) {
        self.panel = Some(open);
        if !open {
            self.picked = None;
        }

        cx.notify();
    }
}
