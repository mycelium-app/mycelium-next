//! Saves Mycelium's rules for tools as those of the groups here.

use std::collections::{BTreeMap, BTreeSet};

use runtime_import::{GroupRules, Reason, ServerRules, Setup, read_rules};
use runtime_protocol::{
    command::{CommandError, ErrorReason},
    id::{GroupId, McpServerId},
    import::{ImportedRules, OpenedTools, Place, RuleCollection, RuleProblem, RuleProblemKind},
    raw::RawJson,
    settings::{Group, Rule, SettingId},
};
use serde_json::Value;
use tokio::time::timeout;

use super::{Answer, LOOK_FOR_GROUP_EVERY, new_group};
use crate::{
    chats::Chats,
    mycelium::{ListedGroup, Login, Problem},
    refusal::refusal,
};

/// Mycelium's rules, and the names of the servers here.
struct Found {
    groups: Vec<(Option<GroupId>, Place, GroupRules)>,
    names: BTreeMap<McpServerId, String>,
}

impl Chats {
    pub(super) async fn find_rules(&self) -> Answer<Vec<RuleCollection>> {
        let login = self.imports().login()?;
        let found = self.rules_of_mycelium(&login).await?;
        let collections = found.groups.into_iter().map(|(_, place, rules)| {
            let missing = rules.left_out.iter();
            let missing = missing.filter(|it| !is_imported(kind_of(it.reason)));
            let missing: Vec<usize> = missing.map(|it| it.rules).collect();
            RuleCollection {
                place,
                rules: rules
                    .servers
                    .values()
                    .map(count)
                    .chain(missing.clone())
                    .sum(),
                servers: rules.servers.len() + missing.len(),
            }
        });
        Ok(collections.filter(|it| it.rules > 0).collect())
    }

    /// Goes on when nobody waits for it any more.
    pub(super) async fn import_rules(
        &self,
        groups: BTreeSet<Option<GroupId>>,
    ) -> Answer<ImportedRules> {
        let chats = self.clone();
        let importing = tokio::spawn(async move {
            let login = chats.imports().login()?;
            let mut found = chats.rules_of_mycelium(&login).await?;
            found.groups.retain(|(group, _, _)| groups.contains(group));
            if found.groups.len() < groups.len() {
                let unknown = "Mycelium does not have one of these groups any more. Read the list of rules again";
                return Err(refusal(ErrorReason::InvalidRequest, unknown));
            }

            chats.save_rules(&found).await
        });
        importing.await.unwrap_or_else(|_| {
            let failed = "The import of the rules ended because of an error in Mycelium Runtime";
            Err(refusal(ErrorReason::Internal, failed))
        })
    }

    async fn rules_of_mycelium(&self, login: &Login) -> Answer<Found> {
        let setup = login.setup().await;
        let setup = setup.map_err(|problem| self.imports().refuse(&problem))?;
        let unreadable = || self.imports().refuse(&Problem::Unreadable);
        let groups = setup.get("groups").cloned().unwrap_or_default();
        let groups: Vec<ListedGroup> = serde_json::from_value(groups).map_err(|_| unreadable())?;
        let setup: Setup =
            serde_json::from_value(Value::Object(setup)).map_err(|_| unreadable())?;
        let servers = self.network().servers_at(setup.addresses()).await?;
        let names = servers.iter().map(|(name, it)| (it.id, name.clone()));
        let names = names.collect();
        let known: Vec<_> = servers.into_iter().map(|(_, known)| known).collect();
        let mut rules = read_rules(&setup, &known);
        let places = self.places_of(groups).into_iter();
        let groups = places.map(|(group, place)| {
            let rules = rules.remove(&group).unwrap_or_default();
            (group, place, rules)
        });
        Ok(Found {
            groups: groups.collect(),
            names,
        })
    }

    /// Saves them all at once, on top of what the groups are by then.
    async fn save_rules(&self, found: &Found) -> Answer<ImportedRules> {
        let network = self.network();
        let mut news = network.follow_settings();
        loop {
            news.mark_unchanged();
            let settings = network.settings()?;
            let mut saved = ImportedRules {
                total: 0,
                imported: 0,
                opened: Vec::new(),
                problems: Vec::new(),
            };
            let (mut changes, mut based_on) = (Vec::new(), Vec::new());
            for (group, place, rules) in &found.groups {
                let id = SettingId::Group(*group);
                let before = settings.iter().find(|(it, _)| *it == id);
                let before = before.map(|(_, value)| value.clone());
                let mut now = match &before {
                    Some(before) => read_group(before)?,
                    None => self.group_of(place)?,
                };
                let as_before = now.clone();
                add_rules(&mut now, place, rules, &mut saved);
                if before.is_some() {
                    let opened = rules.servers.iter().filter_map(|(server, rules)| {
                        let name = found.names.get(server).unwrap_or(&rules.name);
                        opened_tools(&as_before, &now, *server, name, rules, place)
                    });
                    saved.opened.extend(opened);
                }

                if before.is_none() || now != as_before {
                    let now = RawJson::of(&now);
                    let now =
                        now.map_err(|error| refusal(ErrorReason::Internal, error.to_string()))?;
                    changes.push((id.clone(), Some(now)));
                    based_on.push((id, before));
                }
            }

            if changes.is_empty() {
                return Ok(saved);
            }

            match network.change_settings(changes, based_on).await {
                Err(error) if error.reason == ErrorReason::Changed => {
                    let _ = timeout(LOOK_FOR_GROUP_EVERY, news.changed()).await;
                }
                changed => return changed.map(|()| saved),
            }
        }
    }

    fn group_of(&self, place: &Place) -> Answer<Group> {
        let Place::Group { group, name, .. } = place else {
            let missing = "The settings of No Group are missing";
            return Err(refusal(ErrorReason::Internal, missing));
        };
        let machine = self.network().machine().ok_or_else(super::no_groups)?;
        Ok(new_group(*group, name.clone(), machine))
    }
}

fn read_group(setting: &RawJson) -> Result<Group, CommandError> {
    setting.read().map_err(|_| {
        let unreadable =
            "A newer version of Mycelium Runtime changed one of these groups. Update this machine";
        refusal(ErrorReason::Unavailable, unreadable)
    })
}

/// The rule for a server's other tools counts as one.
fn count(rules: &ServerRules) -> usize {
    rules.tools.len() + 1
}

fn kind_of(reason: Reason) -> RuleProblemKind {
    match reason {
        Reason::ServerMissing => RuleProblemKind::NoServer,
        Reason::SeveralServers => RuleProblemKind::SeveralServers,
        Reason::AddressShortened => RuleProblemKind::AddressShortened,
        Reason::FieldLimits => RuleProblemKind::FieldLimits,
        Reason::EditedAnswers => RuleProblemKind::EditedAnswers,
        Reason::KindsOfModel => RuleProblemKind::KindsOfModel,
    }
}

fn is_imported(kind: RuleProblemKind) -> bool {
    match kind {
        RuleProblemKind::NoServer
        | RuleProblemKind::SeveralServers
        | RuleProblemKind::KeptHere
        | RuleProblemKind::AddressShortened => false,
        RuleProblemKind::FieldLimits
        | RuleProblemKind::EditedAnswers
        | RuleProblemKind::KindsOfModel => true,
    }
}

/// `None` if nothing that was denied before is allowed now.
fn opened_tools(
    before: &Group,
    now: &Group,
    server: McpServerId,
    name: &str,
    rules: &ServerRules,
    place: &Place,
) -> Option<OpenedTools> {
    let is_opened = |before: Rule, now: Rule| before == Rule::Deny && now != Rule::Deny;
    let tools = rules.tools.keys().filter(|tool| {
        let [before, now] = [before, now].map(|group| group.tool_rule(server, tool, None));
        is_opened(before, now)
    });
    let opened = OpenedTools {
        place: place.clone(),
        server: name.to_owned(),
        tools: tools.cloned().collect(),
        other_tools: is_opened(before.server_rule(server), now.server_rule(server)),
    };
    (opened.other_tools || !opened.tools.is_empty()).then_some(opened)
}

/// Keeps each rule that the group has, and counts what became of the new ones.
fn add_rules(group: &mut Group, place: &Place, rules: &GroupRules, saved: &mut ImportedRules) {
    let mut problems: BTreeMap<(&str, RuleProblemKind), usize> = BTreeMap::new();
    let mut imported: BTreeMap<&str, usize> = BTreeMap::new();
    for (server, wanted) in &rules.servers {
        let kept = add_server(group, *server, wanted);
        saved.total += count(wanted);
        *imported.entry(&wanted.name).or_default() += count(wanted) - kept;
        if kept > 0 {
            let kept_here = (wanted.name.as_str(), RuleProblemKind::KeptHere);
            *problems.entry(kept_here).or_default() += kept;
        }
    }

    for left_out in &rules.left_out {
        let name = left_out.server.as_str();
        let kind = kind_of(left_out.reason);
        *problems.entry((name, kind)).or_default() += left_out.rules;
        if !is_imported(kind) {
            saved.total += left_out.rules;
        }
    }

    saved.imported += imported.values().sum::<usize>();
    let problems = problems.into_iter().map(|((name, kind), rules)| {
        let of_server = imported.get(name).copied().unwrap_or_default();
        let most = if is_imported(kind) { of_server } else { rules };
        ((name, kind), rules.min(most))
    });
    let problems = problems.filter(|(_, rules)| *rules > 0);
    saved
        .problems
        .extend(problems.map(|((name, kind), rules)| RuleProblem {
            place: place.clone(),
            server: name.to_owned(),
            kind,
            rules,
        }));
}

/// Returns how many of the rules lost to another one that is set here. A rule for the whole
/// server is set for each tool without its own.
fn add_server(group: &mut Group, server: McpServerId, wanted: &ServerRules) -> usize {
    let of_server = group.server_rules.get(&server).copied();
    let mut of_tools = group.tools.remove(&server).unwrap_or_default();
    let is_kept = |set: Option<Rule>, wanted: Rule| set.is_some_and(|set| set != wanted);
    let mut kept = usize::from(is_kept(of_server, wanted.others));
    for (tool, rule) in &wanted.tools {
        let set = of_tools.get(tool).copied().or(of_server);
        kept += usize::from(is_kept(set, *rule));
        if set.is_none() && *rule != wanted.others {
            of_tools.insert(tool.clone(), *rule);
        }
    }

    group.server_rules.entry(server).or_insert(wanted.others);
    if !of_tools.is_empty() {
        group.tools.insert(server, of_tools);
    }

    kept
}
