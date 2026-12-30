//! What people wrote in Artefacts for the agents. The ledger keeps the newest copy, so
//! every machine can start a chat with it while Artefacts is out of reach.

use base64::{Engine, engine::general_purpose::URL_SAFE_NO_PAD};
use runtime_protocol::{
    app::NetworkIdentity,
    id::McpServerId,
    mcp::{Instructions, McpServer, NamedGroup, NetworkKey, Secret, ServerKind, Signing},
    signed_call::PrivateKey,
};
use serde_json::json;

use super::{tools::entered, *};

/// Never change these: the network would get another ID or key.
const NETWORK_ID: &str = "mycelium runtime 2026 network id";
const SIGNING_KEY: &str = "mycelium runtime 2026 signed calls";

impl Network {
    pub fn identity(&self) -> Answer<NetworkIdentity> {
        self.place()?.identity()
    }

    /// The text for all chats, then the one for this group, from this machine's copy.
    pub fn instructions(&self, group: Option<GroupId>) -> Answer<Option<String>> {
        let settings = self.settings().unwrap_or_default();
        let kept = settings.iter().filter_map(|(id, kept)| match id {
            SettingId::Instructions(_) => Some(kept.read::<Instructions>()),
            _ => None,
        });
        let kept: Vec<_> = kept.collect::<Result<_, _>>().map_err(|error| {
            internal(format!(
                "The instructions for agents cannot be read: {error}"
            ))
        })?;
        let for_all = kept.iter().map(|it| &it.for_all);
        let for_group = kept.iter().filter_map(|it| it.groups.get(&group?));
        let texts = for_all.chain(for_group).map(String::as_str);
        let texts: Vec<_> = texts.filter(|text| !text.trim().is_empty()).collect();

        Ok((!texts.is_empty()).then(|| texts.join("\n\n")))
    }
}

impl Place {
    /// Only the ledger's leader saves them, and only from the address that the server
    /// has now. Others are dropped, because a newer copy comes from elsewhere.
    pub(super) async fn keep_instructions(
        &self,
        server: McpServerId,
        address: &Secret,
        instructions: &Instructions,
    ) -> Answer<()> {
        let ledger = self.ledger()?;
        let has_address = |facts: &Facts| {
            let entered = entered(facts, server).ok().flatten();
            facts.settings.contains_key(&SettingId::McpServer(server))
                && entered.and_then(|entered| entered.address).as_ref() == Some(address)
        };
        let facts = self.facts()?;
        if !self.leads() || !has_address(&facts) {
            return Ok(());
        }

        let kept = [(SettingId::Instructions(server), Some(json(instructions)?))];
        let allowed = |before: &Facts, _: &Facts| match has_address(before) {
            true => Ok(()),
            false => Err("This MCP server has another address now".into()),
        };
        let changed = ledger.change_settings(&kept, &[], allowed).await;
        changed.map_err(not_changed)?;
        let name = proven_name(server);
        let proven = ledger.set_secret(&name, None, Some(address.expose()));
        proven.await.map_err(not_changed)?;
        self.catch_up().await.map(drop)
    }

    /// Has calls signed for the servers that sent instructions from the address they
    /// have now. No other server learns which chat and group a call comes from. Every server
    /// gets the network's ID and public key, for a sign-in.
    pub(super) fn sign_calls(&self, facts: &Facts, servers: &mut [McpServer]) {
        let signing = self.signing();
        let network = signing.as_ref().and_then(|signing| {
            let key = PrivateKey::from_jwk(&signing.key).ok()?;
            let key: Value = key.public_jwk().read().ok()?;
            Some(NetworkKey {
                network: signing.network.clone(),
                public_key: key["x"].as_str()?.to_owned(),
            })
        });
        for server in servers {
            if let ServerKind::Http(http) = &mut server.kind {
                let proven = facts.secrets.get(&proven_name(server.id));
                let is_proven = proven.is_some_and(|proven| proven == http.address.expose());
                http.signing = signing.clone().filter(|_| is_proven);
                http.network.clone_from(&network);
            }
        }
    }

    pub(super) fn identity(&self) -> Answer<NetworkIdentity> {
        let signing = self.signing().ok_or_else(|| {
            refusal(
                ErrorReason::Unavailable,
                "Ask a control plane node for the network identity",
            )
        })?;
        let key = PrivateKey::from_jwk(&signing.key)
            .map_err(|_| internal("The network signing key cannot be read"))?;

        Ok(NetworkIdentity {
            id: signing.network,
            machine: self.mesh.machine().clone(),
            key: key.public_jwk(),
        })
    }

    /// The same on every control plane node, also after a restore, because the
    /// network keeps its ledger's key.
    pub(super) fn signing(&self) -> Option<Signing> {
        let ledger_key = self.saved.ledger_key?;
        let id = blake3::derive_key(NETWORK_ID, &ledger_key);
        let key = blake3::derive_key(SIGNING_KEY, &ledger_key);
        let key = json!({ "kty": "OKP", "crv": "Ed25519", "d": URL_SAFE_NO_PAD.encode(key) });
        Some(Signing {
            network: URL_SAFE_NO_PAD.encode(id),
            key: Secret::new(key.to_string()),
        })
    }
}

impl Told {
    /// Without the instructions of groups whose chats `machine` may not open.
    pub(super) fn for_machine(mut self, machine: &MachineId) -> Self {
        let rules = rules(self.settings.iter().map(|(id, value)| (id, value)));
        for (id, kept) in &mut self.settings {
            if matches!(id, SettingId::Instructions(_))
                && let Ok(mut instructions) = kept.read::<Instructions>()
            {
                let groups = &mut instructions.groups;
                groups.retain(|group, _| rules.may_open(Some(*group), machine).is_ok());
                if let Ok(readable) = RawJson::of(&instructions) {
                    *kept = readable;
                }
            }
        }

        self
    }
}

pub(super) fn named_groups(facts: &Facts) -> Vec<NamedGroup> {
    let groups = facts.settings.iter().filter_map(|(id, group)| {
        let SettingId::Group(Some(id)) = id else {
            return None;
        };
        let name = group.read::<Group>().ok()?.name;
        Some(NamedGroup { id: *id, name })
    });
    groups.collect()
}

/// Of the secret with the address that instructions last came from.
pub(super) fn proven_name(server: McpServerId) -> String {
    format!("mcp/{server}/instructions")
}

#[cfg(test)]
mod tests {
    #![allow(clippy::unwrap_used)]

    use runtime_protocol::signed_call::PrivateKey;

    use super::{
        tools::{
            tests::{LONG_ENOUGH, enter, open, two_nodes},
            usable_servers,
        },
        *,
    };

    const ADDRESS: &str = "https://one.example.com/mcp";

    fn instructions(for_all: &str, groups: &[(GroupId, &str)]) -> Instructions {
        let groups = groups.iter().map(|(id, text)| (*id, (*text).to_owned()));
        Instructions {
            for_all: for_all.to_owned(),
            groups: groups.collect(),
        }
    }

    async fn keep(network: &Network, server: McpServerId, sent: &Instructions) {
        let place = network.place().unwrap();
        let address = Secret::new(ADDRESS);
        let kept = place.keep_instructions(server, &address, sent);
        kept.await.unwrap();
    }

    fn signings(network: &Network) -> Vec<Option<Signing>> {
        let place = network.place().unwrap();
        let facts = place.facts().unwrap();
        let mut servers = usable_servers(&facts);
        place.sign_calls(&facts, &mut servers);
        let kinds = servers.into_iter().map(|server| server.kind);
        let signings = kinds.filter_map(|kind| match kind {
            ServerKind::Http(http) => Some(http.signing),
            _ => None,
        });
        signings.collect()
    }

    #[tokio::test]
    async fn a_chat_gets_the_text_for_all_and_then_that_of_its_own_group() {
        let ([atlas, _orion], server) = two_nodes().await;
        let [work, home] = [GroupId::generate(), GroupId::generate()];
        let sent = instructions("Be brief.", &[(work, "Use the tide table."), (home, "\n")]);
        keep(&atlas.0, server, &sent).await;

        let read = |group| atlas.0.instructions(group).unwrap();

        assert_eq!(
            read(Some(work)).unwrap(),
            "Be brief.\n\nUse the tide table."
        );
        for other in [Some(home), Some(GroupId::generate()), None] {
            assert_eq!(read(other).unwrap(), "Be brief.");
        }
    }

    #[tokio::test]
    async fn a_new_message_replaces_everything_that_was_there() {
        let ([atlas, _orion], server) = two_nodes().await;
        let work = GroupId::generate();
        let sent = instructions("Be brief.", &[(work, "Use the tide table.")]);
        keep(&atlas.0, server, &sent).await;

        keep(&atlas.0, server, &instructions("Be kind.", &[])).await;
        let read = atlas.0.instructions(Some(work)).unwrap();
        assert_eq!(read.unwrap(), "Be kind.");

        keep(&atlas.0, server, &instructions("", &[])).await;
        assert_eq!(atlas.0.instructions(Some(work)).unwrap(), None);
    }

    #[tokio::test]
    async fn a_worker_learns_the_instructions_of_its_own_groups_only() {
        let ([atlas, _orion], server) = two_nodes().await;
        let willow = open().await;
        let mut invitation = atlas.0.invite().unwrap();
        let code = invitation.code().to_string();
        let joining = async { Ok(invitation.next().await.unwrap()) };
        let (found, joining) = tokio::try_join!(willow.0.find(&code, None), joining).unwrap();
        let admitted = atlas.0.admit(joining, "willow".to_owned(), Role::Worker);
        tokio::try_join!(admitted, willow.0.join(found)).unwrap();
        let [open, closed] = [GroupId::generate(), GroupId::generate()];
        let groups = [(open, willow.0.machine()), (closed, atlas.0.machine())];
        let groups = groups.map(|(id, machine)| {
            let group = no_group(machine.into_iter().collect());
            (SettingId::Group(Some(id)), Some(json(&group).unwrap()))
        });
        atlas
            .0
            .change_settings(groups.to_vec(), Vec::new())
            .await
            .unwrap();

        let sent = instructions("", &[(open, "For willow."), (closed, "Not for willow.")]);
        keep(&atlas.0, server, &sent).await;
        let mut settings = willow.0.follow_settings();
        let arrived = async {
            while willow.0.instructions(Some(open)).unwrap().is_none() {
                settings.changed().await.unwrap();
            }
        };
        timeout(LONG_ENOUGH, arrived).await.unwrap();

        assert_eq!(willow.0.instructions(Some(closed)).unwrap(), None);
        let on_atlas = atlas.0.instructions(Some(closed)).unwrap();
        assert_eq!(on_atlas.unwrap(), "Not for willow.");
    }

    #[tokio::test]
    async fn calls_are_signed_only_for_the_address_that_sent_instructions() {
        let ([atlas, _orion], server) = two_nodes().await;
        assert_eq!(signings(&atlas.0), [None]);

        keep(&atlas.0, server, &instructions("Be brief.", &[])).await;
        let proven = signings(&atlas.0);
        let [Some(signing)] = &proven[..] else {
            panic!("calls are not signed");
        };
        PrivateKey::from_jwk(&signing.key).unwrap();

        enter(&atlas.0, server, "https://two.example.com/mcp").await;
        assert_eq!(signings(&atlas.0), [None]);
        let kept = atlas.0.instructions(None).unwrap();
        assert_eq!(kept.unwrap(), "Be brief.", "the last copy stays");
    }

    #[tokio::test]
    async fn a_late_message_from_an_earlier_address_changes_nothing() {
        let ([atlas, _orion], server) = two_nodes().await;
        keep(&atlas.0, server, &instructions("Be brief.", &[])).await;
        enter(&atlas.0, server, "https://two.example.com/mcp").await;

        keep(&atlas.0, server, &instructions("Too late.", &[])).await;

        let kept = atlas.0.instructions(None).unwrap();
        assert_eq!(kept.unwrap(), "Be brief.");
        assert_eq!(signings(&atlas.0), [None]);
    }

    #[tokio::test]
    async fn the_instructions_go_with_their_server() {
        let ([atlas, _orion], server) = two_nodes().await;
        keep(&atlas.0, server, &instructions("Be brief.", &[])).await;

        let removed = vec![(SettingId::McpServer(server), None)];
        atlas.0.change_settings(removed, Vec::new()).await.unwrap();

        assert_eq!(atlas.0.instructions(None).unwrap(), None);
        let facts = atlas.0.place().unwrap().facts().unwrap();
        assert!(!facts.secrets.contains_key(&proven_name(server)));
    }

    #[tokio::test]
    async fn every_control_plane_node_signs_for_the_same_network() {
        let ([atlas, orion], _server) = two_nodes().await;
        let [atlas, orion] = [&atlas.0, &orion.0].map(|node| node.place().unwrap().signing());
        assert!(atlas.is_some());
        assert_eq!(atlas, orion);
    }
}
