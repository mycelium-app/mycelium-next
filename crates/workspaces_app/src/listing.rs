//! Which workspaces there are, and where each stands.

use runtime_protocol::{
    command::ChatSummary,
    git::Repository,
    id::{ChatId, GroupId, HarnessId, MachineId, Timestamp},
    log::{ChatFolder, Status},
};
use ui_chat::{chats::Chats, repository, view::chat_title};
use workspaces_protocol::ASSISTANT_TAG;

use crate::{records::Records, widgets::folder_name};

/// In the order of the list.
#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub enum Stage {
    NeedsInput,
    Failed,
    ToReview,
    Working,
    Settled,
}

impl Stage {
    pub const ALL: [Self; 5] = [
        Self::NeedsInput,
        Self::Failed,
        Self::ToReview,
        Self::Working,
        Self::Settled,
    ];

    pub fn name(self) -> &'static str {
        match self {
            Self::NeedsInput => "Needs input",
            Self::Failed => "Failed",
            Self::ToReview => "Ready to review",
            Self::Working => "Working",
            Self::Settled => "Settled",
        }
    }
}

/// A chat of Workspaces, as the lists show it.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Entry {
    pub chat: ChatId,
    pub name: String,
    pub group: Option<GroupId>,
    /// The name of its folder or repository. `None` for an empty folder of the chat's
    /// own.
    pub folder: Option<String>,
    /// Whether the chat's folder stays when it is deleted.
    pub keeps_folder: bool,
    /// Whether the chat's folder was cloned from a repository.
    pub repository: bool,
    pub machine: Option<MachineId>,
    /// `None` until an agent is chosen.
    pub harness: Option<HarnessId>,
    pub stage: Stage,
    pub at: Timestamp,
    /// `None` if Runtime does not have the chat yet.
    pub archived: Option<bool>,
}

/// The workspaces, most recently active first.
pub fn workspaces(chats: &Chats, records: &Records) -> Vec<Entry> {
    let mut entries: Vec<Entry> = chats
        .list()
        .into_iter()
        .flatten()
        .filter(|summary| !is_assistant(summary))
        .map(|summary| entry(summary, chats, records))
        .collect();
    entries.sort_by_key(|entry| std::cmp::Reverse(entry.at));
    entries
}

pub fn is_assistant(summary: &ChatSummary) -> bool {
    let mut tags = summary.tags.iter();
    tags.any(|tag| tag.as_str() == ASSISTANT_TAG)
}

pub fn entry(summary: &ChatSummary, chats: &Chats, records: &Records) -> Entry {
    let chat = summary.chat;
    let at = chats.last_active(summary);
    let kept = records.workspace(summary.group, chat);
    let seen_at = kept.and_then(|kept| kept.seen_at);
    let folder = match (summary.repository.as_ref(), &summary.folder) {
        (Some(repository), _) => Some(folder_of(repository, chats)),
        (None, ChatFolder::Chosen(path)) => Some(folder_name(path).to_owned()),
        (None, ChatFolder::Throwaway) => None,
    };
    let keeps_folder = matches!(summary.folder, ChatFolder::Chosen(_));
    Entry {
        chat,
        name: name(summary, records),
        group: summary.group,
        folder,
        keeps_folder,
        repository: summary.repository.is_some(),
        machine: summary.machine.clone(),
        harness: summary.agent.clone(),
        stage: stage(
            summary.status,
            chats.has_refused(chat),
            records.flag(summary.group, chat).is_some() || records.asks(chat),
            seen_at.is_some_and(|seen| seen >= at),
        ),
        at,
        archived: chats.archived(summary),
    }
}

/// The name of its folder, which is the name of its repository unless another chat has
/// a repository of that name.
fn folder_of(cloned: &Repository, chats: &Chats) -> String {
    let name = repository::name(cloned);
    let mut known = chats.list().into_iter().flatten();
    let clashes = known.any(|summary| {
        summary
            .repository
            .as_ref()
            .is_some_and(|other| repository::name(other) == name && other.address != cloned.address)
    });
    match clashes {
        true => repository::full_name(cloned).to_owned(),
        false => name.to_owned(),
    }
}

/// What the person calls it, or else the title of the chat.
pub fn name(summary: &ChatSummary, records: &Records) -> String {
    let kept = records.workspace(summary.group, summary.chat);
    let name = kept.and_then(|kept| kept.name.clone());
    name.unwrap_or_else(|| chat_title(summary).to_string())
}

fn stage(status: Status, has_refused: bool, is_flagged: bool, is_seen: bool) -> Stage {
    match status {
        Status::Waiting => Stage::NeedsInput,
        _ if is_flagged => Stage::NeedsInput,
        Status::Failed => Stage::Failed,
        _ if has_refused => Stage::Failed,
        Status::Starting | Status::Working | Status::Paused => Stage::Working,
        Status::Idle if is_seen => Stage::Settled,
        Status::Idle => Stage::ToReview,
    }
}

/// "now", "2m", "3h" or "7d".
pub fn short_age(at: Timestamp, now: Timestamp) -> String {
    let minutes = now.0.saturating_sub(at.0) / 60_000;
    match minutes {
        0 => "now".to_owned(),
        1..60 => format!("{minutes}m"),
        60..1440 => format!("{}h", minutes / 60),
        _ => format!("{}d", minutes / 1440),
    }
}

/// The folders that workspaces already use on a machine, most recently used first.
pub fn known_folders(chats: &Chats, machine: Option<&MachineId>) -> Vec<String> {
    let mut summaries: Vec<_> = chats.list().into_iter().flatten().collect();
    summaries.sort_by_key(|summary| std::cmp::Reverse(chats.last_active(summary)));
    let mut folders: Vec<String> = Vec::new();
    for summary in summaries {
        if let ChatFolder::Chosen(path) = &summary.folder
            && summary.machine.as_ref() == machine
            && !folders.contains(path)
        {
            folders.push(path.clone());
        }
    }

    folders
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_workspace_stands_where_a_person_is_needed_most() {
        let idle = |is_seen| stage(Status::Idle, false, false, is_seen);
        assert_eq!(idle(false), Stage::ToReview);
        assert_eq!(idle(true), Stage::Settled);
        assert_eq!(
            stage(Status::Working, false, true, true),
            Stage::NeedsInput,
            "a flag"
        );
        assert_eq!(
            stage(Status::Idle, true, false, true),
            Stage::Failed,
            "a message that was not sent"
        );
        assert_eq!(stage(Status::Waiting, true, false, true), Stage::NeedsInput);
        assert_eq!(stage(Status::Paused, false, false, true), Stage::Working);
    }

    #[test]
    fn an_age_has_one_unit() {
        let minute = 60_000;
        let now = Timestamp(100 * 24 * 60 * minute);
        let age = |minutes: u64| short_age(Timestamp(now.0 - minutes * minute), now);
        assert_eq!(age(0), "now");
        assert_eq!(age(59), "59m");
        assert_eq!(age(60), "1h");
        assert_eq!(age(1439), "23h");
        assert_eq!(age(7 * 1440 + 5), "7d");
        assert_eq!(
            short_age(Timestamp(now.0 + minute), now),
            "now",
            "a clock ahead"
        );
    }
}
