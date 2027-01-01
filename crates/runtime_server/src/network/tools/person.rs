//! The channels on which a window uses an MCP server as the person who signed in to it.

use super::*;

const NOT_ALLOWED: &str = "This machine may no longer change settings";

/// A channel's place among those that this node has open, given back when dropped.
struct Taken {
    place: Arc<Place>,
    channel: ChannelId,
    server: McpServerId,
    caller: MachineId,
    process: mpsc::Sender<ToMcp>,
}

impl Drop for Taken {
    fn drop(&mut self) {
        self.place.tools.state().persons.remove(&self.channel);
    }
}

impl Network {
    /// Opens a channel on which a window here, or one of `phone`, uses the server as the
    /// person who signed in. The phone has to have the right to change settings too, and the
    /// caller closes the channel once it has not.
    pub async fn open_person_channel(
        &self,
        phone: Option<&MachineId>,
        server: McpServerId,
    ) -> Answer<ChannelEnd> {
        let place = self.place()?;
        if let Some(phone) = phone {
            let may_change = place.rules().may_change_settings(phone);
            may_change.map_err(not_allowed)?;
        }

        let mut result = Err(out_of_contact());
        if place.takes_part() {
            match place.take_person_place(place.mesh.machine(), server) {
                Ok(taken) => {
                    let [window, end] = ChannelEnd::pair();
                    tokio::spawn(taken.serve(end));
                    return Ok(window);
                }
                Err(error) if is_worth_asking_another(&error) => result = Err(error),
                Err(error) => return Err(error),
            }
        }

        for node in self.other_control_plane_nodes() {
            let opened = async {
                let opened = place.mesh.open(&node, PERSON_CHANNEL, Priority::Normal);
                let mut stream = opened.await?;
                write_message(&mut stream.send, &serde_json::to_vec(&server)?).await?;
                let accepted = read_message(&mut stream.recv).await?;
                let accepted: Answer<()> = serde_json::from_slice(&accepted)?;
                anyhow::Ok(accepted.map(|()| ChannelEnd::over(stream)))
            };
            match timeout(TAKE_REQUEST_WITHIN, opened).await {
                Ok(Ok(Err(error))) if is_worth_asking_another(&error) => result = Err(error),
                Ok(Ok(answer)) => return answer,
                Ok(Err(_)) | Err(_) => {}
            }
        }

        result
    }
}

impl Place {
    /// `caller` is the machine of the window, as this node knows it.
    pub(in crate::network) async fn accept_person_channel(
        self: &Arc<Self>,
        caller: MachineId,
        server: McpServerId,
        mut stream: Stream,
    ) -> Result<()> {
        let taken = self.take_person_place(&caller, server);
        let answer = serde_json::to_vec(&taken.as_ref().map(drop))?;
        write_message(&mut stream.send, &answer).await?;
        if let Ok(taken) = taken {
            taken.serve(ChannelEnd::over(stream)).await;
        }

        Ok(())
    }

    fn take_person_place(
        self: &Arc<Self>,
        caller: &MachineId,
        server: McpServerId,
    ) -> Answer<Taken> {
        let facts = self.facts()?;
        rules(&facts.settings)
            .may_change_settings(caller)
            .map_err(not_allowed)?;
        if !facts.settings.contains_key(&SettingId::McpServer(server)) {
            return Err(unknown_server());
        }

        super::server(&facts, server)?;
        let process = self.tools.process()?;
        let channel = self.servers.next_channel();
        let mut state = self.tools.state();
        let status = state.servers.get(&server);
        let Some(person) = status.and_then(|status| status.person.as_ref()) else {
            let state = status.map(|status| &status.state);
            let is_unknown = matches!(
                state,
                None | Some(ServerState::Connecting | ServerState::Unreachable(_))
            );
            return Err(if is_unknown {
                refusal(
                    ErrorReason::Unavailable,
                    "Runtime does not know this server's addresses yet. Try again in a moment",
                )
            } else {
                refusal(
                    ErrorReason::InvalidRequest,
                    "This server cannot be used as a person",
                )
            });
        };
        if person.state != PersonState::SignedIn {
            return Err(refusal(
                ErrorReason::InvalidRequest,
                "Sign in to this server first",
            ));
        }

        let of_caller = state.persons.values();
        let of_caller = of_caller.filter(|person| person.machine == *caller).count();
        if of_caller >= MOST_PERSONS_OF_A_MACHINE || state.persons.len() >= MOST_PERSONS {
            return Err(refusal(
                ErrorReason::Unavailable,
                "Too many windows use MCP servers. Close one and try again",
            ));
        }

        let person = Person {
            machine: caller.clone(),
            window: None,
        };
        state.persons.insert(channel, person);
        drop(state);

        Ok(Taken {
            place: self.clone(),
            channel,
            server,
            caller: caller.clone(),
            process,
        })
    }
}

impl Taken {
    /// Passes messages on until either side closes the channel, or the window's machine loses
    /// the right to change settings.
    async fn serve(self, end: ChannelEnd) {
        let ChannelEnd {
            to_other,
            mut from_other,
        } = end;
        let Ok(ledger) = self.place.ledger() else {
            return;
        };
        let mut changes = ledger.changes();
        let (open, closed) = oneshot::channel();
        {
            let mut state = self.place.tools.state();
            let Some(person) = state.persons.get_mut(&self.channel) else {
                to_other.close(Some(SERVERS_STOPPED.to_owned()));
                return;
            };
            person.window = Some(Window {
                to: to_other,
                _open: open,
            });
        }

        let channel = self.channel;
        let opened = ToMcp::PersonOpened {
            channel,
            server: self.server,
        };
        if self.process.send(opened).await.is_err() {
            self.close(SERVERS_STOPPED);
            return;
        }

        let passing = async {
            while let Ok((message, _room)) = from_other.next().await {
                if let Err(error) = ToOther::check(&message) {
                    self.close(&error.message);
                    return;
                }

                let message = ToMcp::FromPerson { channel, message };
                if self.process.send(message).await.is_err() {
                    self.close(SERVERS_STOPPED);
                    return;
                }
            }
        };
        let watching = async {
            loop {
                if !self.is_allowed() {
                    self.close(NOT_ALLOWED);
                    return;
                }

                if !changes.next().await {
                    self.close(SERVERS_STOPPED);
                    return;
                }
            }
        };
        tokio::select! {
            () = passing => {}
            () = watching => {}
            _ = closed => {}
        }

        self.place.tools.state().persons.remove(&channel);
        let _ = self.process.send(ToMcp::PersonClosed { channel }).await;
    }

    fn is_allowed(&self) -> bool {
        self.place.facts().is_ok_and(|facts| {
            let rules = rules(&facts.settings);
            rules.may_change_settings(&self.caller).is_ok()
        })
    }

    fn close(&self, reason: &str) {
        self.place.tools.state().close_person(self.channel, reason);
    }
}

#[cfg(test)]
mod tests {
    #![allow(clippy::unwrap_used)]

    use runtime_protocol::{
        mcp::PersonAccess,
        settings::{Machine, Role},
    };

    use super::*;
    use crate::network::{
        json, no_group,
        tools::tests::{LONG_ENOUGH, add_server, atlas_and_orion, enter, stand_in},
    };

    struct Setup {
        atlas: (Network, tempfile::TempDir),
        orion: (Network, tempfile::TempDir),
        server: McpServerId,
        to_mcp: mpsc::Sender<ToMcp>,
        heard: mpsc::Receiver<ToMcp>,
    }

    /// The control plane node atlas with a server that a person signed in to, and the worker
    /// orion, which may change settings.
    async fn setup() -> Setup {
        let [atlas, orion] = atlas_and_orion(Role::Worker).await;
        let server = add_server(&atlas.0).await;
        enter(&atlas.0, server, "https://one.example.com/mcp").await;
        let (to_mcp, heard) = stand_in(&atlas.0.place().unwrap());
        set_right(&atlas.0, &orion.0, true).await;
        let setup = Setup {
            atlas,
            orion,
            server,
            to_mcp,
            heard,
        };
        setup.says(Some(PersonState::SignedIn));
        setup
    }

    async fn set_right(atlas: &Network, orion: &Network, can_change_settings: bool) {
        let id = SettingId::Machine(orion.machine().unwrap());
        let settings = atlas.settings().unwrap();
        let (_, machine) = settings.into_iter().find(|(it, _)| *it == id).unwrap();
        let mut machine: Machine = machine.read().unwrap();
        machine.can_change_settings = can_change_settings;
        let changes = vec![(id, Some(json(&machine).unwrap()))];
        atlas.change_settings(changes, Vec::new()).await.unwrap();
    }

    impl Setup {
        /// What `runtime_mcp` says about the server.
        fn says(&self, person: Option<PersonState>) {
            let person = person.map(|state| PersonAccess {
                api: "com.example.notes".to_owned(),
                origin: "https://one.example.com".to_owned(),
                state,
                match_groups: None,
                deletes_matches: false,
                removed_at: None,
            });
            let status = ServerStatus {
                person,
                ..status(self.server, ServerState::Ready)
            };
            self.tells(FromMcp::ServerChanged(status));
        }

        fn tells(&self, message: FromMcp) {
            let place = self.atlas.0.place().unwrap();
            place.hear_tool_message(message, &self.to_mcp, &mut JoinSet::new());
        }

        async fn hears(&mut self) -> ToMcp {
            let heard = timeout(LONG_ENOUGH, self.heard.recv()).await;
            heard.unwrap().unwrap()
        }

        async fn hears_opened(&mut self) -> ChannelId {
            let heard = self.hears().await;
            let ToMcp::PersonOpened { channel, server } = heard else {
                panic!("{heard:?} opens no channel");
            };
            assert_eq!(server, self.server);
            channel
        }

        async fn hears_closed(&mut self) -> ChannelId {
            loop {
                if let ToMcp::PersonClosed { channel } = self.hears().await {
                    return channel;
                }
            }
        }
    }

    /// Asks until the node is in reach.
    async fn open_channel(node: &Network, server: McpServerId) -> Answer<ChannelEnd> {
        let asking = async {
            loop {
                match node.open_person_channel(None, server).await {
                    Err(error) if error.reason == ErrorReason::Unavailable => {
                        tokio::task::yield_now().await;
                    }
                    answer => return answer,
                }
            }
        };
        timeout(LONG_ENOUGH, asking).await.unwrap()
    }

    async fn gets(window: &mut ChannelEnd) -> Result<RawJson, Option<String>> {
        let next = timeout(LONG_ENOUGH, window.from_other.next()).await;
        next.unwrap().map(|(message, _)| message)
    }

    fn text(text: &str) -> RawJson {
        RawJson::of(&text).unwrap()
    }

    #[tokio::test]
    async fn a_window_on_a_worker_uses_a_server_until_it_closes_the_channel() {
        let mut setup = setup().await;
        let opened = open_channel(&setup.orion.0, setup.server).await;
        let mut window = opened.unwrap();
        let channel = setup.hears_opened().await;

        assert!(window.to_other.send(text("asked")));
        let message = text("asked");
        assert_eq!(setup.hears().await, ToMcp::FromPerson { channel, message });
        let message = text("answered");
        setup.tells(FromMcp::ToPerson { channel, message });
        assert_eq!(gets(&mut window).await, Ok(text("answered")));

        window.to_other.close(None);

        assert_eq!(setup.hears().await, ToMcp::PersonClosed { channel });
    }

    #[tokio::test]
    async fn a_machine_that_cannot_change_settings_is_refused_whatever_it_believes() {
        let setup = setup().await;
        let (atlas, orion) = (&setup.atlas.0, &setup.orion.0);
        set_right(atlas, orion, false).await;
        let place = orion.place().unwrap();
        let id = SettingId::Machine(orion.machine().unwrap());
        place.told.send_modify(|told| {
            for (setting, value) in &mut told.settings {
                if *setting == id {
                    let mut machine: Machine = value.read().unwrap();
                    machine.can_change_settings = true;
                    *value = json(&machine).unwrap();
                }
            }
        });

        let refused = open_channel(orion, setup.server).await.map(drop);

        assert_eq!(refused.unwrap_err().reason, ErrorReason::NotAllowed);
    }

    #[tokio::test]
    async fn a_server_that_cannot_be_used_as_a_person_opens_no_channel() {
        let setup = setup().await;
        let reason = async || {
            let refused = open_channel(&setup.atlas.0, setup.server).await;
            refused.map(drop).unwrap_err().reason
        };

        setup.says(None);
        assert_eq!(reason().await, ErrorReason::InvalidRequest);
        for state in [PersonState::NotSignedIn, PersonState::Expired] {
            setup.says(Some(state));
            assert_eq!(reason().await, ErrorReason::InvalidRequest);
        }
    }

    #[tokio::test]
    async fn a_server_whose_addresses_are_not_known_yet_can_be_tried_again() {
        let setup = setup().await;
        let unreachable = ServerState::Unreachable("Nothing answers".to_owned());
        for state in [ServerState::Connecting, unreachable] {
            setup.tells(FromMcp::ServerChanged(status(setup.server, state)));

            let refused = setup.atlas.0.open_person_channel(None, setup.server).await;

            assert_eq!(
                refused.map(drop).unwrap_err().reason,
                ErrorReason::Unavailable
            );
        }
    }

    #[tokio::test]
    async fn a_channel_that_opens_or_sends_after_runtime_mcp_ended_closes_with_a_reason() {
        for is_open in [false, true] {
            let mut setup = setup().await;
            let place = setup.atlas.0.place().unwrap();
            let taken = place.take_person_place(place.mesh.machine(), setup.server);
            let [mut window, end] = ChannelEnd::pair();
            if is_open {
                tokio::spawn(taken.unwrap().serve(end));
                setup.hears_opened().await;
                setup.heard.close();
                assert!(window.to_other.send(text("asked")));
            } else {
                setup.heard.close();
                tokio::spawn(taken.unwrap().serve(end));
            }

            let reason = gets(&mut window).await.unwrap_err();
            assert_eq!(reason.as_deref(), Some(SERVERS_STOPPED));
        }
    }

    #[tokio::test]
    async fn a_channel_closes_with_a_reason_once_the_machine_loses_the_right() {
        let mut setup = setup().await;
        let opened = open_channel(&setup.orion.0, setup.server).await;
        let mut window = opened.unwrap();
        let channel = setup.hears_opened().await;

        set_right(&setup.atlas.0, &setup.orion.0, false).await;

        assert_eq!(setup.hears_closed().await, channel);
        let reason = gets(&mut window).await.unwrap_err();
        assert_eq!(reason.as_deref(), Some(NOT_ALLOWED));
    }

    #[tokio::test]
    async fn a_channel_closes_with_a_reason_once_the_machine_is_removed() {
        let mut setup = setup().await;
        let place = setup.atlas.0.place().unwrap();
        let machine = setup.orion.0.machine().unwrap();
        let taken = place.take_person_place(&machine, setup.server).unwrap();
        let [mut window, end] = ChannelEnd::pair();
        tokio::spawn(taken.serve(end));
        let channel = setup.hears_opened().await;

        let atlas = &setup.atlas.0;
        let group = no_group(BTreeSet::from_iter(atlas.machine()));
        let removed = vec![
            (SettingId::Machine(machine), None),
            (SettingId::Group(None), Some(json(&group).unwrap())),
        ];
        atlas.change_settings(removed, Vec::new()).await.unwrap();

        assert_eq!(setup.hears_closed().await, channel);
        let reason = gets(&mut window).await.unwrap_err();
        assert_eq!(reason.as_deref(), Some(NOT_ALLOWED));
    }

    #[tokio::test]
    async fn a_channel_closes_with_a_reason_once_runtime_mcp_stops() {
        let mut setup = setup().await;
        let opened = open_channel(&setup.atlas.0, setup.server).await;
        let mut window = opened.unwrap();
        setup.hears_opened().await;

        let place = setup.atlas.0.place().unwrap();
        drop(Stopping(&place.tools));

        let reason = gets(&mut window).await.unwrap_err();
        assert_eq!(reason.as_deref(), Some(SERVERS_STOPPED));
    }

    #[tokio::test]
    async fn a_window_that_does_not_read_loses_only_its_own_channel() {
        let mut setup = setup().await;
        let slow = open_channel(&setup.atlas.0, setup.server).await;
        let mut slow = slow.unwrap();
        let slow_channel = setup.hears_opened().await;
        let other = open_channel(&setup.atlas.0, setup.server).await;
        let mut other = other.unwrap();
        let other_channel = setup.hears_opened().await;
        let large = text(&"m".repeat(1024 * 1024 - 2));

        for _ in 0..5 {
            let (channel, message) = (slow_channel, large.clone());
            setup.tells(FromMcp::ToPerson { channel, message });
        }

        assert_eq!(setup.hears_closed().await, slow_channel);
        for _ in 0..4 {
            assert_eq!(gets(&mut slow).await, Ok(large.clone()));
        }

        let reason = gets(&mut slow).await.unwrap_err();
        assert_eq!(
            reason.as_deref(),
            Some("The window was too slow to take its messages")
        );
        let (channel, message) = (other_channel, text("answered"));
        setup.tells(FromMcp::ToPerson { channel, message });
        assert_eq!(gets(&mut other).await, Ok(text("answered")));
    }

    #[tokio::test]
    async fn a_machine_has_room_for_sixteen_channels() {
        let mut setup = setup().await;
        let mut windows = Vec::new();
        for _ in 0..MOST_PERSONS_OF_A_MACHINE {
            let opened = open_channel(&setup.orion.0, setup.server).await;
            windows.push(opened.unwrap());
        }

        let refused = setup.orion.0.open_person_channel(None, setup.server).await;
        assert_eq!(
            refused.map(drop).unwrap_err().reason,
            ErrorReason::Unavailable
        );
        windows.pop().unwrap().to_other.close(None);
        setup.hears_closed().await;

        let opened = setup.orion.0.open_person_channel(None, setup.server).await;
        opened.map(drop).unwrap();
    }
}
