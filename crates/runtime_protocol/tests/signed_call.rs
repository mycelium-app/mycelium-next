#![allow(clippy::unwrap_used)]

use runtime_protocol::{
    id::AppId,
    mcp::Secret,
    raw::RawJson,
    signed_call::{Call, Checked, Origin, PrivateKey, SignError, audience_of, check},
};
use serde::Deserialize;
use serde_json::{Value, json};

/// `now` of the test vectors.
const NOW: u64 = 1_799_064_000;

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct Vectors {
    network: String,
    key_id: String,
    audience: String,
    tool: String,
    now: String,
    public_key: Value,
    private_key_for_tests_only: Value,
    arguments: Vec<Arguments>,
    calls: Vec<SignedCall>,
}

#[derive(Deserialize)]
struct Arguments {
    name: String,
    arguments: RawJson,
    hash: String,
}

#[derive(Deserialize)]
struct SignedCall {
    name: String,
    token: String,
    accepted: bool,
}

impl Vectors {
    fn read() -> Self {
        serde_json::from_str(include_str!("signed-call-vectors.json")).unwrap()
    }

    fn call(&self) -> Call<'_> {
        Call {
            network: &self.network,
            audience: &self.audience,
            tool: &self.tool,
            arguments: Some(&self.arguments[0].arguments),
        }
    }

    fn public_key(&self) -> RawJson {
        RawJson::of(&self.public_key).unwrap()
    }

    fn private_key(&self) -> PrivateKey {
        let key = Secret::new(self.private_key_for_tests_only.to_string());
        PrivateKey::from_jwk(&key).unwrap()
    }

    fn check(&self, token: &str, now: u64) -> Option<Checked> {
        check(&self.call(), &self.public_key(), token, now)
    }

    fn valid(&self) -> &str {
        &self.calls[0].token
    }
}

fn origin() -> Origin {
    Origin {
        chat: "chat-1".to_owned(),
        group: None,
        agent: "Release captain".to_owned(),
        approved: false,
    }
}

fn claims_of(token: &str) -> Value {
    use base64::{Engine, engine::general_purpose::URL_SAFE_NO_PAD};

    let claims = token.split('.').nth(1).unwrap();
    serde_json::from_slice(&URL_SAFE_NO_PAD.decode(claims).unwrap()).unwrap()
}

#[test]
fn each_call_of_the_contract_is_accepted_or_refused_as_it_says() {
    let vectors = Vectors::read();
    assert_eq!(vectors.now, "2027-01-04T12:00:00.000Z");
    for call in &vectors.calls {
        let checked = vectors.check(&call.token, NOW);
        assert_eq!(checked.is_some(), call.accepted, "{}", call.name);
    }
}

#[test]
fn an_accepted_call_says_where_it_comes_from() {
    let vectors = Vectors::read();

    let checked = vectors.check(vectors.valid(), NOW).unwrap();

    assert_eq!(checked.origin.group.as_deref(), Some("g-work"));
    assert_eq!(checked.origin.chat, "chat-1");
    assert_eq!(checked.origin.agent, "Release captain");
    assert!(!checked.origin.approved);
    assert_eq!(checked.signed_at, NOW);
    assert_eq!(checked.key_id, vectors.key_id);
    let no_group = vectors.check(&vectors.calls[1].token, NOW).unwrap();
    assert_eq!(no_group.origin.group, None);
}

#[test]
fn a_signature_has_the_hash_of_the_contract_and_is_accepted() {
    let vectors = Vectors::read();
    let key = vectors.private_key();
    assert_eq!(
        key.public_jwk().read::<Value>().unwrap(),
        vectors.public_key
    );
    for case in &vectors.arguments {
        let call = Call {
            arguments: Some(&case.arguments),
            ..vectors.call()
        };

        let token = key.sign(&call, &origin(), NOW).unwrap();

        assert_eq!(claims_of(&token)["args"], case.hash, "{}", case.name);
        let checked = check(&call, &key.public_jwk(), &token, NOW).unwrap();
        assert_eq!(checked.origin, origin());
    }
}

#[test]
fn only_an_approved_call_has_the_claim_that_a_person_allowed_it() {
    let vectors = Vectors::read();
    let sign = |approved| {
        let origin = Origin {
            approved,
            ..origin()
        };
        let signed = vectors.private_key().sign(&vectors.call(), &origin, NOW);
        signed.unwrap()
    };
    let is_approved = |token: &str| vectors.check(token, NOW).unwrap().origin.approved;

    assert!(is_approved(&sign(true)));
    assert!(!is_approved(&sign(false)));
    assert_eq!(claims_of(&sign(false)).get("approved"), None);
}

#[test]
fn each_signature_has_an_id_of_its_own() {
    let vectors = Vectors::read();
    let sign = || {
        let signed = vectors.private_key().sign(&vectors.call(), &origin(), NOW);
        vectors.check(&signed.unwrap(), NOW).unwrap().id
    };

    assert_ne!(sign(), sign());
}

#[test]
fn a_signature_is_for_one_network_server_tool_and_arguments() {
    let vectors = Vectors::read();
    let token = vectors
        .private_key()
        .sign(&vectors.call(), &origin(), NOW)
        .unwrap();
    let swarm = audience_of(&AppId::new("swarm"));
    let other_arguments = RawJson::of(&json!({ "page": "other" })).unwrap();
    let call = vectors.call();

    for other in [
        Call {
            network: "orion",
            ..call
        },
        Call {
            audience: &swarm,
            ..call
        },
        Call {
            tool: "delete_page",
            ..call
        },
        Call {
            arguments: Some(&other_arguments),
            ..call
        },
        Call {
            arguments: None,
            ..call
        },
    ] {
        let checked = check(&other, &vectors.public_key(), &token, NOW);
        assert_eq!(checked, None, "{other:?}");
    }
}

#[test]
fn missing_arguments_count_as_an_empty_object() {
    let vectors = Vectors::read();
    let empty = RawJson::parse("{ }".to_owned()).unwrap();
    let with = |arguments| Call {
        arguments,
        ..vectors.call()
    };

    let token = vectors
        .private_key()
        .sign(&with(None), &origin(), NOW)
        .unwrap();

    let checked = check(&with(Some(&empty)), &vectors.public_key(), &token, NOW);
    assert!(checked.is_some());
}

#[test]
fn clocks_may_differ_by_five_seconds() {
    let vectors = Vectors::read();
    let is_accepted = |now| vectors.check(vectors.valid(), now).is_some();

    assert!(!is_accepted(NOW - 6));
    assert!(is_accepted(NOW - 5));
    assert!(is_accepted(NOW + 65));
    assert!(!is_accepted(NOW + 66));
    let checked = vectors.check(vectors.valid(), NOW).unwrap();
    assert_eq!(checked.usable_until, NOW + 65);
}

#[test]
fn a_changed_signature_is_refused() {
    let vectors = Vectors::read();
    let (signed, signature) = vectors.valid().rsplit_once('.').unwrap();
    let of_another = vectors.calls[1].token.rsplit_once('.').unwrap().1;

    for token in [
        String::new(),
        "..".to_owned(),
        signed.to_owned(),
        format!("{signed}."),
        format!("{signed}.{of_another}"),
        format!("{signed}.{signature}.{signature}"),
    ] {
        assert_eq!(vectors.check(&token, NOW), None, "{token}");
    }
}

#[test]
fn what_cannot_be_signed_is_an_error() {
    let vectors = Vectors::read();
    let too_large = RawJson::parse("1e999".to_owned()).unwrap();
    let call = Call {
        arguments: Some(&too_large),
        ..vectors.call()
    };
    let signed = vectors.private_key().sign(&call, &origin(), NOW);
    assert_eq!(signed, Err(SignError::InvalidArguments));

    for key in ["", "{}", &vectors.public_key.to_string()] {
        let read = PrivateKey::from_jwk(&Secret::new(key));
        assert_eq!(read.err(), Some(SignError::InvalidKey));
    }
}
