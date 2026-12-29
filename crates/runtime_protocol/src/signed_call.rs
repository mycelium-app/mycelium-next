//! The signature that proves to an MCP server which chat a tool call comes from,
//! as `docs/signed-calls.md` of Mycelium Artefacts describes it.

mod canonical_json;

use base64::{Engine, engine::general_purpose::URL_SAFE_NO_PAD};
use ed25519_dalek::{Signature, Signer, SigningKey, VerifyingKey};
use serde::{Deserialize, Serialize, de::DeserializeOwned};
use sha2::{Digest, Sha256};
use uuid::Uuid;

use crate::{id::AppId, mcp::Secret, raw::RawJson};
use canonical_json::canonical;

/// Where the signature is, in `params._meta` of a call.
pub const KEY: &str = "mycelium/call";
const LONGEST_LIFE: u64 = 60;
const CLOCKS_DIFFER_BY: u64 = 5;

/// The call as the server receives it, with the server's own name for the tool.
#[derive(Clone, Copy, Debug)]
pub struct Call<'a> {
    /// The ID of the network that signs.
    pub network: &'a str,
    /// The server, by its MCP address, or by [`audience_of`] for an app.
    pub audience: &'a str,
    pub tool: &'a str,
    /// `None` counts as `{}`.
    pub arguments: Option<&'a RawJson>,
}

/// What the network that signs a call says about it, from its own records.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Origin {
    pub chat: String,
    /// `None` is No Group.
    pub group: Option<String>,
    /// The name to show for the agent.
    pub agent: String,
    /// A person allowed the call. Only an app's own server is told.
    pub approved: bool,
}

/// A call whose signature is valid. The server still has to refuse it if it
/// accepted the same `id` with the same `key_id` before.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Checked {
    pub origin: Origin,
    pub key_id: String,
    pub id: String,
    /// In seconds since 1970.
    pub signed_at: u64,
    /// In seconds since 1970. Afterwards the call is refused by its time alone.
    pub usable_until: u64,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, thiserror::Error)]
pub enum SignError {
    #[error("the network's key is not a private Ed25519 key")]
    InvalidKey,
    #[error(
        "the arguments name a member twice, or hold a number, a text or a depth that cannot be signed"
    )]
    InvalidArguments,
}

/// The private key of a network.
#[derive(Clone)]
pub struct PrivateKey(SigningKey);

#[derive(Serialize, Deserialize)]
struct Header {
    alg: String,
    kid: String,
}

#[derive(Serialize, Deserialize)]
struct Claims {
    iss: String,
    aud: String,
    iat: u64,
    exp: u64,
    jti: String,
    #[serde(deserialize_with = "Option::deserialize")]
    group: Option<String>,
    chat: String,
    agent: String,
    tool: String,
    args: String,
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    approved: bool,
}

#[derive(Deserialize)]
struct Jwk {
    kty: String,
    crv: String,
    x: Option<String>,
    d: Option<Secret>,
}

impl Jwk {
    fn is_ed25519(&self) -> bool {
        self.kty == "OKP" && self.crv == "Ed25519"
    }
}

impl PrivateKey {
    /// Reads a JWK with `kty`, `crv` and `d`.
    pub fn from_jwk(key: &Secret) -> Result<Self, SignError> {
        let jwk: Option<Jwk> = serde_json::from_str(key.expose()).ok();
        let bytes = jwk
            .filter(Jwk::is_ed25519)
            .and_then(|jwk| jwk.d)
            .and_then(|private| URL_SAFE_NO_PAD.decode(private.expose()).ok())
            .and_then(|private| private.try_into().ok());
        bytes
            .map(|bytes| Self(SigningKey::from_bytes(&bytes)))
            .ok_or(SignError::InvalidKey)
    }

    /// The public key as a JWK, for the servers.
    pub fn public_jwk(&self) -> RawJson {
        RawJson::parse(public_jwk(&self.0.verifying_key())).expect("this is JSON")
    }

    /// A signature for one call, valid for 60 seconds. `now` is in seconds since
    /// 1970. A retry needs a new one.
    pub fn sign(&self, call: &Call<'_>, origin: &Origin, now: u64) -> Result<String, SignError> {
        let header = Header {
            alg: "EdDSA".to_owned(),
            kid: key_id(&self.0.verifying_key()),
        };
        let claims = Claims {
            iss: call.network.to_owned(),
            aud: call.audience.to_owned(),
            iat: now,
            exp: now + LONGEST_LIFE,
            jti: Uuid::new_v4().to_string(),
            group: origin.group.clone(),
            chat: origin.chat.clone(),
            agent: origin.agent.clone(),
            tool: call.tool.to_owned(),
            args: hash_of(call.arguments).ok_or(SignError::InvalidArguments)?,
            approved: origin.approved,
        };
        let signed = format!("{}.{}", write_part(&header), write_part(&claims));
        let signature = self.0.sign(signed.as_bytes()).to_bytes();

        Ok(format!("{signed}.{}", URL_SAFE_NO_PAD.encode(signature)))
    }
}

/// The audience of calls to an app's own server.
pub fn audience_of(app: &AppId) -> String {
    format!("mycelium-app:{app}")
}

/// Checks that the holder of `public_key`, a JWK, signed exactly this call and that
/// it can be used at `now`, in seconds since 1970. `None` if not.
pub fn check(call: &Call<'_>, public_key: &RawJson, signature: &str, now: u64) -> Option<Checked> {
    let key = read_public_key(public_key)?;
    let key_id = key_id(&key);
    let (signed, signature) = signature.rsplit_once('.')?;
    let (header, claims) = signed.split_once('.')?;
    let header: Header = read_part(header)?;
    if header.alg != "EdDSA" || header.kid != key_id {
        return None;
    }

    let signature = URL_SAFE_NO_PAD.decode(signature).ok()?;
    let signature = Signature::from_slice(&signature).ok()?;
    key.verify_strict(signed.as_bytes(), &signature).ok()?;

    let claims: Claims = read_part(claims)?;
    let is_for_this_call = claims.iss == call.network
        && claims.aud == call.audience
        && claims.tool == call.tool
        && claims.args == hash_of(call.arguments)?;
    let life = claims.exp.checked_sub(claims.iat)?;
    let usable_until = claims.exp.checked_add(CLOCKS_DIFFER_BY)?;
    let is_current = life <= LONGEST_LIFE
        && claims.iat <= now.saturating_add(CLOCKS_DIFFER_BY)
        && now <= usable_until;
    let has_id = (16..=200).contains(&claims.jti.chars().count());

    (is_for_this_call && is_current && has_id).then_some(Checked {
        origin: Origin {
            chat: claims.chat,
            group: claims.group,
            agent: claims.agent,
            approved: claims.approved,
        },
        key_id,
        id: claims.jti,
        signed_at: claims.iat,
        usable_until,
    })
}

fn hash_of(arguments: Option<&RawJson>) -> Option<String> {
    let canonical = canonical(arguments.map_or("{}", RawJson::as_str))?;
    Some(URL_SAFE_NO_PAD.encode(Sha256::digest(canonical)))
}

/// The JWK thumbprint of RFC 7638.
fn key_id(key: &VerifyingKey) -> String {
    URL_SAFE_NO_PAD.encode(Sha256::digest(public_jwk(key)))
}

/// With its members in the order that the thumbprint needs.
fn public_jwk(key: &VerifyingKey) -> String {
    let x = URL_SAFE_NO_PAD.encode(key.as_bytes());
    format!(r#"{{"crv":"Ed25519","kty":"OKP","x":"{x}"}}"#)
}

fn read_public_key(key: &RawJson) -> Option<VerifyingKey> {
    let jwk: Jwk = key.read().ok()?;
    if !jwk.is_ed25519() {
        return None;
    }

    let bytes = URL_SAFE_NO_PAD.decode(jwk.x?).ok()?;
    VerifyingKey::try_from(bytes.as_slice()).ok()
}

fn write_part<T: Serialize>(part: &T) -> String {
    let json = serde_json::to_vec(part).expect("text and numbers are always valid JSON");
    URL_SAFE_NO_PAD.encode(json)
}

fn read_part<T: DeserializeOwned>(part: &str) -> Option<T> {
    let json = URL_SAFE_NO_PAD.decode(part).ok()?;
    serde_json::from_slice(&json).ok()
}
