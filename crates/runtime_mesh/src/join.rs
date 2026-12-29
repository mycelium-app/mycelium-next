use std::{fmt, io, str::FromStr, time::Duration};

use data_encoding::{BASE64_NOPAD, HEXLOWER};
use hkdf::Hkdf;
use runtime_protocol::id::MachineId;
use sha2::{Digest, Sha256};
use tokio::{
    io::{AsyncReadExt, AsyncWriteExt},
    sync::mpsc,
    time::timeout,
};
use tokio_util::sync::{CancellationToken, DropGuard};
use x25519_dalek::{X25519_BASEPOINT_BYTES, x25519};

use crate::{
    key::RelayAddress,
    mesh::GREETING_TIMEOUT,
    pictures::{Pictures, pictures},
    stream::Stream,
    transport::Connection,
};

const CODE_VERSION: &str = "2";
const MAX_NAME_CHARACTERS: usize = 60;
const CONFIRMED: u8 = 1;
/// How long a confirmed connection stays open, so the other side hears of it.
const FAREWELL: Duration = Duration::from_secs(10);

/// Finds one machine of a network. It gives no access.
#[derive(Clone, PartialEq, Eq)]
pub struct JoinCode {
    machine: MachineId,
    ticket: [u8; 16],
    relays: Vec<RelayAddress>,
}

impl JoinCode {
    /// The machine that made the code.
    pub fn machine(&self) -> &MachineId {
        &self.machine
    }

    /// The network's own relays.
    pub fn relays(&self) -> &[RelayAddress] {
        &self.relays
    }
}

impl fmt::Display for JoinCode {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        let ticket = HEXLOWER.encode(&self.ticket);
        let relays: Vec<_> = self.relays.iter().map(RelayAddress::to_string).collect();

        write!(
            formatter,
            "{CODE_VERSION}.{}.{ticket}.{}",
            self.machine,
            relays.join(",")
        )
    }
}

impl fmt::Debug for JoinCode {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(formatter, "JoinCode({:?})", self.machine)
    }
}

impl FromStr for JoinCode {
    type Err = JoinError;

    fn from_str(text: &str) -> Result<Self, Self::Err> {
        parse(text).ok_or(JoinError::InvalidCode)
    }
}

fn parse(text: &str) -> Option<JoinCode> {
    let parts: Vec<_> = text.trim().splitn(4, '.').collect();
    let [CODE_VERSION, machine, ticket, relays] = parts[..] else {
        return None;
    };
    let ticket = HEXLOWER.decode(ticket.as_bytes()).ok()?;

    Some(JoinCode {
        machine: MachineId::new(machine),
        ticket: ticket.try_into().ok()?,
        relays: relays
            .split(',')
            .filter(|relay| !relay.is_empty())
            .map(|relay| relay.parse().ok())
            .collect::<Option<_>>()?,
    })
}

#[derive(Debug, thiserror::Error)]
pub enum JoinError {
    #[error("the code is not complete, or another version made it")]
    InvalidCode,
    #[error("the machine that made the code was not found")]
    NotFound,
    #[error("the code is no longer valid, or the connection was lost")]
    Ended,
    #[error("the other machine did not confirm")]
    NotConfirmed,
}

/// Open until it is dropped.
pub struct Invitation {
    code: JoinCode,
    joining: mpsc::Receiver<Joining>,
    ended: CancellationToken,
    _end: DropGuard,
}

impl Invitation {
    pub fn code(&self) -> &JoinCode {
        &self.code
    }

    /// The next machine that used the code, which may be a stranger. While one
    /// waits here, others are refused. `None` once another invitation replaced
    /// this one or the mesh closed, and a machine that still waits is refused.
    pub async fn next(&mut self) -> Option<Joining> {
        tokio::select! {
            biased;
            () = self.ended.cancelled() => {}
            joining = self.joining.recv() => return joining,
        }

        self.joining.close();
        while self.joining.recv().await.is_some() {}

        None
    }
}

/// The mesh's half of an invitation. Dropping it ends the invitation, and
/// every exchange in progress with it.
pub struct OpenInvitation {
    desk: Desk,
    _end: DropGuard,
}

impl OpenInvitation {
    pub fn desk(&self) -> Desk {
        self.desk.clone()
    }

    pub fn ended(&self) -> CancellationToken {
        self.desk.ended.clone()
    }
}

/// Where machines that use the code are received.
#[derive(Clone)]
pub struct Desk {
    ticket: [u8; 16],
    joining: mpsc::Sender<Joining>,
    ended: CancellationToken,
}

pub fn invite(machine: MachineId, relays: Vec<RelayAddress>) -> (OpenInvitation, Invitation) {
    let ticket = rand::random();
    let (sender, joining) = mpsc::channel(1);
    let ended = CancellationToken::new();
    let open = OpenInvitation {
        desk: Desk {
            ticket,
            joining: sender,
            ended: ended.clone(),
        },
        _end: ended.clone().drop_guard(),
    };
    let invitation = Invitation {
        code: JoinCode {
            machine,
            ticket,
            relays,
        },
        joining,
        ended: ended.clone(),
        _end: ended.drop_guard(),
    };

    (open, invitation)
}

/// Both machines know each other's key and show pictures. Neither trusts the
/// other yet. Dropping it refuses the other machine.
pub struct Joining {
    machine: MachineId,
    name: Option<String>,
    pictures: Pictures,
    connection: Connection,
    stream: Stream,
    confirmed: bool,
}

impl Joining {
    /// The machine that will be let in if both sides confirm.
    pub fn machine(&self) -> &MachineId {
        &self.machine
    }

    /// What the machine that asks to join calls itself. Nobody has checked it.
    /// It has at most 60 characters and nothing invisible that changes how it is shown.
    pub fn name(&self) -> Option<&str> {
        self.name.as_deref()
    }

    /// The other machine shows the same seven in the same order, unless
    /// someone is in between.
    pub fn pictures(&self) -> &Pictures {
        &self.pictures
    }

    /// Call it when the person says that the pictures match. It returns once
    /// the person has confirmed on the other machine too, however long that
    /// takes.
    pub async fn confirm(mut self) -> Result<MachineId, JoinError> {
        let answer = self.exchange_confirmations().await;

        if !matches!(answer, Ok(CONFIRMED)) {
            return Err(JoinError::NotConfirmed);
        }

        self.confirmed = true;

        let connection = self.connection.clone();

        tokio::spawn(async move {
            let _ = timeout(FAREWELL, connection.closed()).await;
            connection.close();
        });

        Ok(self.machine.clone())
    }

    async fn exchange_confirmations(&mut self) -> io::Result<u8> {
        self.stream.send.write_u8(CONFIRMED).await?;
        self.stream.send.flush().await?;
        self.stream.recv.read_u8().await
    }
}

impl Drop for Joining {
    fn drop(&mut self) {
        if !self.confirmed {
            self.connection.close();
        }
    }
}

impl Desk {
    pub async fn meet(self, connection: Connection, machine: &MachineId) {
        let met = self
            .ended
            .run_until_cancelled(self.receive(&connection, machine))
            .await;

        if met != Some(true) {
            connection.close();
        }
    }

    async fn receive(&self, connection: &Connection, machine: &MachineId) -> bool {
        let exchanged = timeout(GREETING_TIMEOUT, async {
            let mut stream = connection.accept().await?;
            let shown: [u8; 16] = read_array(&mut stream).await?;

            if shown != self.ticket {
                return Err(io::ErrorKind::PermissionDenied.into());
            }

            let name = read_name(&mut stream).await?;
            let place = self.joining.try_reserve().map_err(io::Error::other)?;
            let pictures =
                exchange_as_inviter(connection, &mut stream, machine, self.ticket).await?;

            io::Result::Ok((place, stream, name, pictures))
        })
        .await;

        let Ok(Ok((place, stream, name, pictures))) = exchanged else {
            return false;
        };

        place.send(Joining {
            machine: connection.machine.clone(),
            name,
            pictures,
            connection: connection.clone(),
            stream,
            confirmed: false,
        });

        true
    }
}

pub async fn ask(
    connection: Connection,
    machine: &MachineId,
    code: &JoinCode,
    name: Option<&str>,
) -> Result<Joining, JoinError> {
    let name = name.and_then(presentable);
    let exchanged = timeout(
        GREETING_TIMEOUT,
        exchange_as_joiner(&connection, machine, code.ticket, name.as_deref()),
    )
    .await;

    let Ok(Ok((stream, pictures))) = exchanged else {
        connection.close();
        return Err(JoinError::Ended);
    };

    Ok(Joining {
        machine: connection.machine.clone(),
        name,
        pictures,
        connection,
        stream,
        confirmed: false,
    })
}

/// The inviter promises its one-time key before it sees the joiner's, as in
/// Matrix, so neither side can try many keys until the pictures match.
async fn exchange_as_inviter(
    connection: &Connection,
    stream: &mut Stream,
    machine: &MachineId,
    ticket: [u8; 16],
) -> io::Result<Pictures> {
    let own = OneTimeKey::generate();
    stream
        .send
        .write_all(&promise(&own.public, &ticket))
        .await?;

    let theirs = read_array(stream).await?;
    stream.send.write_all(&own.public).await?;

    compare(
        &own,
        theirs,
        &Party(&connection.machine, theirs),
        &Party(machine, own.public),
    )
}

async fn exchange_as_joiner(
    connection: &Connection,
    machine: &MachineId,
    ticket: [u8; 16],
    name: Option<&str>,
) -> io::Result<(Stream, Pictures)> {
    let mut stream = connection.open().await?;
    stream.send.write_all(&ticket).await?;
    write_name(&mut stream, name.unwrap_or_default()).await?;

    let promised: [u8; 32] = read_array(&mut stream).await?;
    let own = OneTimeKey::generate();
    stream.send.write_all(&own.public).await?;

    let theirs = read_array(&mut stream).await?;

    if promise(&theirs, &ticket) != promised {
        return Err(io::ErrorKind::InvalidData.into());
    }

    let pictures = compare(
        &own,
        theirs,
        &Party(machine, own.public),
        &Party(&connection.machine, theirs),
    )?;

    Ok((stream, pictures))
}

/// Without characters that change how the text around them is shown, or that
/// cannot be seen.
fn presentable(name: &str) -> Option<String> {
    let visible: String = name
        .chars()
        .filter(|character| !character.is_control() && !is_invisible(*character))
        .collect();
    let name: String = visible.trim().chars().take(MAX_NAME_CHARACTERS).collect();

    (!name.is_empty()).then_some(name)
}

/// Unicode's marks for the direction of text, line and paragraph ends, and
/// spaces without a width. Joiners stay, because emoji and some scripts need
/// them.
fn is_invisible(character: char) -> bool {
    matches!(
        character,
        '\u{61c}'
            | '\u{200b}'
            | '\u{200e}'
            | '\u{200f}'
            | '\u{2028}'..='\u{202e}'
            | '\u{2060}'..='\u{2069}'
            | '\u{feff}'
    )
}

async fn write_name(stream: &mut Stream, name: &str) -> io::Result<()> {
    let length = u8::try_from(name.len()).map_err(io::Error::other)?;
    stream.send.write_u8(length).await?;
    stream.send.write_all(name.as_bytes()).await
}

async fn read_name(stream: &mut Stream) -> io::Result<Option<String>> {
    let length = stream.recv.read_u8().await?;
    let mut name = vec![0; usize::from(length)];
    stream.recv.read_exact(&mut name).await?;

    Ok(presentable(&String::from_utf8_lossy(&name)))
}

async fn read_array<const N: usize>(stream: &mut Stream) -> io::Result<[u8; N]> {
    let mut bytes = [0; N];
    stream.recv.read_exact(&mut bytes).await?;

    Ok(bytes)
}

struct OneTimeKey {
    secret: [u8; 32],
    public: [u8; 32],
}

impl OneTimeKey {
    fn generate() -> Self {
        Self::from_secret(rand::random())
    }

    fn from_secret(secret: [u8; 32]) -> Self {
        Self {
            secret,
            public: x25519(secret, X25519_BASEPOINT_BYTES),
        }
    }
}

struct Party<'a>(&'a MachineId, [u8; 32]);

fn promise(public: &[u8; 32], ticket: &[u8; 16]) -> [u8; 32] {
    Sha256::new()
        .chain_update(public)
        .chain_update(ticket)
        .finalize()
        .into()
}

/// Matrix's `curve25519-hkdf-sha256`, from "SAS HKDF calculation" in its
/// specification, with machine keys in place of user and device IDs.
fn compare(
    own: &OneTimeKey,
    theirs: [u8; 32],
    joiner: &Party,
    inviter: &Party,
) -> io::Result<Pictures> {
    let shared = x25519(own.secret, theirs);

    if shared == [0; 32] {
        return Err(io::ErrorKind::InvalidData.into());
    }

    let info = format!(
        "MYCELIUM_RUNTIME_SAS|{}|{}|{}|{}",
        joiner.0,
        BASE64_NOPAD.encode(&joiner.1),
        inviter.0,
        BASE64_NOPAD.encode(&inviter.1),
    );
    let mut bytes = [0; 6];

    Hkdf::<Sha256>::new(None, &shared)
        .expand(info.as_bytes(), &mut bytes)
        .map_err(io::Error::other)?;

    Ok(pictures(bytes))
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::key::SecretKey;

    /// The expected numbers were calculated with Node's own X25519 and HKDF.
    #[test]
    fn both_sides_calculate_the_same_known_pictures() {
        let joiner_key = OneTimeKey::from_secret([1; 32]);
        let inviter_key = OneTimeKey::from_secret([2; 32]);
        let joiner_machine = SecretKey::from_bytes(&[3; 32]).machine();
        let inviter_machine = SecretKey::from_bytes(&[4; 32]).machine();
        let joiner = Party(&joiner_machine, joiner_key.public);
        let inviter = Party(&inviter_machine, inviter_key.public);

        for (own, theirs) in [(&joiner_key, &inviter_key), (&inviter_key, &joiner_key)] {
            let pictures = compare(own, theirs.public, &joiner, &inviter).unwrap();

            assert_eq!(
                pictures.map(|picture| picture.number),
                [19, 3, 11, 7, 5, 39, 18]
            );
        }
    }

    #[test]
    fn refuses_a_one_time_key_that_fixes_the_result() {
        let own = OneTimeKey::generate();
        let machine = SecretKey::generate().machine();
        let party = Party(&machine, own.public);

        assert!(compare(&own, [0; 32], &party, &party).is_err());
    }
}
