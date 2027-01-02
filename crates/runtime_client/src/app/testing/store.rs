use std::collections::BTreeMap;

use runtime_protocol::{
    app::{self, Address, Change, Event, Expects, Record, Scope},
    command::{CommandError, ErrorReason, FromServer, Reply},
    id::{AppId, GroupId, MachineId},
    raw::RawJson,
    settings::Role,
};

use super::{Answer, Connection, ConnectionKind, State, refusal};

const LONGEST_KEY: usize = 200;
const LARGEST_VALUE: usize = 64 * 1024;
const MOST_CHANGES: usize = 100;
const LARGEST_WRITE: usize = 256 * 1024;
const MOST_RECORDS: usize = 20_000;
const LARGEST_APP: usize = 16 * 1024 * 1024;
const MOST_LISTED: u32 = 500;
const LARGEST_PAGE: usize = 4 * 1024 * 1024;

type Records = BTreeMap<Address, Record>;

/// The records of every app.
#[derive(Clone, Default)]
pub(super) struct Store {
    version: u64,
    apps: BTreeMap<AppId, Records>,
}

#[derive(Clone, Debug, PartialEq)]
pub(super) struct Query {
    pub scope: Option<Scope>,
    pub prefix: String,
}

impl Query {
    fn matches(&self, address: &Address) -> bool {
        self.scope.is_none_or(|scope| scope == address.scope)
            && address.key.starts_with(&self.prefix)
    }

    /// Whether everything `other` matches is matched by this one too.
    fn covers(&self, other: &Self) -> bool {
        (self.scope.is_none() || self.scope == other.scope)
            && other.prefix.starts_with(&self.prefix)
    }
}

impl Store {
    pub(super) fn remove_group(&mut self, group: GroupId) {
        self.version += 1;
        for records in self.apps.values_mut() {
            records.retain(|address, _| address.scope != Scope::Group(Some(group)));
        }
    }

    fn write(&mut self, app: &AppId, changes: Vec<Change>) -> Result<u64, CommandError> {
        let records = self.apps.entry(app.clone()).or_default();
        for change in &changes {
            let version = records.get(&change.address).map(|record| record.version);
            let holds = match change.expects {
                Expects::Anything => true,
                Expects::Nothing => version.is_none(),
                Expects::Version(expected) => version == Some(expected),
            };
            if !holds {
                let message = format!("{} has changed", change.address.key);
                return Err(refusal(ErrorReason::Changed, &message));
            }
        }

        let version = self.version + 1;
        let mut written = records.clone();
        for Change { address, value, .. } in changes {
            match value {
                Some(value) => {
                    let record = Record {
                        address: address.clone(),
                        value,
                        version,
                    };
                    written.insert(address, record);
                }
                None => {
                    written.remove(&address);
                }
            }
        }

        if written.len() > MOST_RECORDS {
            return Err(too_large("An app can have at most 20,000 records"));
        }

        let size: usize = written
            .values()
            .map(|record| size_of_record(&record.address, Some(&record.value)))
            .sum();
        if size > LARGEST_APP {
            return Err(too_large("The records of an app can have at most 16 MiB"));
        }

        *records = written;
        self.version = version;
        Ok(version)
    }
}

impl State {
    pub(super) fn answer_store(&mut self, connection: u64, command: app::Command) -> Answer {
        let asking = self.connection_mut(connection);
        let ConnectionKind::Server(app) = asking.kind.clone() else {
            let message = "Only an app's server can use the store";
            return Err(refusal(ErrorReason::NotAllowed, message));
        };
        let machine = asking.machine.clone();
        if !self.machine(&machine).in_network {
            let message = "There is no store outside a network";
            return Err(refusal(ErrorReason::Unavailable, message));
        }

        match command {
            app::Command::Read { address } => {
                check_key(&address.key)?;
                let query = Query {
                    scope: Some(address.scope),
                    prefix: address.key.clone(),
                };
                let mut records = self.readable(connection, &app, &query)?;
                Ok(Reply::App(app::Reply::Record(records.remove(&address))))
            }
            app::Command::List {
                scope,
                prefix,
                after,
                limit,
            } => {
                if !(1..=MOST_LISTED).contains(&limit) {
                    return Err(invalid("A list has a limit of 1 to 500"));
                }

                let records = self.readable(connection, &app, &Query { scope, prefix })?;
                let mut left = records
                    .into_values()
                    .filter(|record| after.as_ref().is_none_or(|after| record.address > *after))
                    .peekable();
                let limit = usize::try_from(limit).unwrap_or(usize::MAX);
                let mut records = Vec::new();
                let mut size = 0;
                while records.len() < limit && size < LARGEST_PAGE {
                    let Some(record) = left.next() else {
                        break;
                    };
                    size += size_of_record(&record.address, Some(&record.value));
                    records.push(record);
                }

                let has_more = left.peek().is_some();
                Ok(Reply::App(app::Reply::Records { records, has_more }))
            }
            app::Command::Write { changes } => {
                check_changes(&changes)?;
                for change in &changes {
                    self.check_scope(&machine, change.address.scope)?;
                }

                if self.is_cut_off(&machine) {
                    return Err(out_of_reach());
                }

                let version = self.store.write(&app, changes)?;
                self.report_records();
                let unsure = &mut self.machine_mut(&machine).next_write_is_unsure;
                if std::mem::take(unsure) {
                    let message = "It may have been saved: read it again before you write again";
                    return Err(refusal(ErrorReason::Unsure, message));
                }

                Ok(Reply::App(app::Reply::Written { version }))
            }
            app::Command::Follow { scope, prefix } => {
                let query = Query { scope, prefix };
                let records = self.readable(connection, &app, &query)?;
                for record in records.values() {
                    let event = Event::Record(record.clone());
                    self.deliver(connection, FromServer::App(event));
                }

                let followed = self.machine_mut(&machine).followed.entry(app).or_default();
                if !followed.contains(&query) {
                    followed.push(query.clone());
                }

                let following = self.connection_mut(connection);
                following.known.extend(records);
                if !following.follows.contains(&query) {
                    following.follows.push(query);
                }

                Ok(Reply::Done)
            }
            app::Command::Unfollow { scope, prefix } => {
                let query = Query { scope, prefix };
                let followed = self.machine_mut(&machine).followed.entry(app).or_default();
                followed.retain(|followed| *followed != query);
                let Connection { follows, known, .. } = self.connection_mut(connection);
                follows.retain(|followed| *followed != query);
                known.retain(|address, _| follows.iter().any(|query| query.matches(address)));
                Ok(Reply::Done)
            }
            _ => Err(invalid("The store does not know this command")),
        }
    }

    /// Sends each server that follows records what is different from what it was
    /// last told.
    pub(super) fn report_records(&mut self) {
        let mut reports = Vec::new();
        for (id, connection) in &self.connections {
            let ConnectionKind::Server(app) = &connection.kind else {
                continue;
            };
            let machine = self.machine(&connection.machine);
            if !machine.in_network || machine.last_copy.is_some() {
                continue;
            }

            let stored = self.store.apps.get(app);
            let current: Records = stored
                .into_iter()
                .flatten()
                .filter(|(address, _)| {
                    connection
                        .follows
                        .iter()
                        .any(|query| query.matches(address))
                        && self.may_read(&connection.machine, address.scope)
                })
                .map(|(address, record)| (address.clone(), record.clone()))
                .collect();
            let gone = connection
                .known
                .keys()
                .filter(|address| !current.contains_key(*address))
                .map(|address| {
                    let hidden = stored.and_then(|records| records.get(address));
                    Event::RecordGone {
                        address: address.clone(),
                        version: hidden.map_or(self.store.version, |record| record.version),
                    }
                });
            let changed = current
                .values()
                .filter(|record| connection.known.get(&record.address) != Some(*record))
                .map(|record| Event::Record(record.clone()));
            let events: Vec<_> = gone.chain(changed).collect();
            reports.push((*id, events, current));
        }

        for (connection, events, current) in reports {
            for event in events {
                self.deliver(connection, FromServer::App(event));
            }

            self.connection_mut(connection).known = current;
        }
    }

    fn readable(
        &self,
        connection: u64,
        app: &AppId,
        query: &Query,
    ) -> Result<Records, CommandError> {
        let connection = &self.connections[&connection];
        if let Some(scope) = query.scope {
            self.check_scope(&connection.machine, scope)?;
        }

        let machine = self.machine(&connection.machine);
        let records = match &machine.last_copy {
            None => self.store.apps.get(app),
            Some(copy) if machine.role == Role::ControlPlane => copy.store.apps.get(app),
            Some(copy) => {
                let mut followed = machine.followed.get(app).into_iter().flatten();
                if !followed.any(|followed| followed.covers(query)) {
                    return Err(out_of_reach());
                }

                copy.store.apps.get(app)
            }
        };

        Ok(records
            .into_iter()
            .flatten()
            .filter(|(address, _)| {
                query.matches(address) && self.may_read(&connection.machine, address.scope)
            })
            .map(|(address, record)| (address.clone(), record.clone()))
            .collect())
    }

    fn may_read(&self, machine: &MachineId, scope: Scope) -> bool {
        match scope {
            Scope::Network => true,
            Scope::Group(group) => {
                let group = self.groups_of(machine).get(&group);
                let sees_all = self.machine(machine).role == Role::ControlPlane;
                group.is_some_and(|group| sees_all || group.machines.contains(machine))
            }
        }
    }

    fn check_scope(&self, machine: &MachineId, scope: Scope) -> Result<(), CommandError> {
        if self.may_read(machine, scope) {
            return Ok(());
        }

        if let Scope::Group(group) = scope
            && !self.groups_of(machine).contains_key(&group)
        {
            return Err(invalid("This group does not exist"));
        }

        let message = "This machine may not use the group";
        Err(refusal(ErrorReason::NotAllowed, message))
    }
}

fn check_changes(changes: &[Change]) -> Result<(), CommandError> {
    if changes.is_empty() {
        return Err(invalid("A write needs a change"));
    }

    if changes.len() > MOST_CHANGES {
        return Err(too_large("A write can have at most 100 changes"));
    }

    let mut size = 0;
    for (place, change) in changes.iter().enumerate() {
        check_key(&change.address.key)?;
        let is_repeated = changes[..place]
            .iter()
            .any(|earlier| earlier.address == change.address);
        if is_repeated {
            return Err(invalid("A write can change each address only once"));
        }

        let value = change.value.as_ref();
        if value.is_some_and(|value| value.as_str().len() > LARGEST_VALUE) {
            return Err(too_large("A value can have at most 64 KiB"));
        }

        size += size_of_record(&change.address, value);
    }

    if size > LARGEST_WRITE {
        return Err(too_large("A write can have at most 256 KiB"));
    }

    Ok(())
}

fn check_key(key: &str) -> Result<(), CommandError> {
    if (1..=LONGEST_KEY).contains(&key.len()) && !key.chars().any(char::is_control) {
        return Ok(());
    }

    Err(invalid(
        "A key has 1 to 200 bytes and no control characters",
    ))
}

fn size_of_record(address: &Address, value: Option<&RawJson>) -> usize {
    address.key.len() + value.map_or(0, |value| value.as_str().len())
}

fn out_of_reach() -> CommandError {
    let message = "Too few voting machines are in reach";
    refusal(ErrorReason::Unavailable, message)
}

fn too_large(message: &str) -> CommandError {
    refusal(ErrorReason::TooLarge, message)
}

fn invalid(message: &str) -> CommandError {
    refusal(ErrorReason::InvalidRequest, message)
}
