//! A desktop on its way between two machines. Each event travels as one compressed
//! message. The other machine answers it with an empty line among its requests, and only
//! a few may lack that, so that a slow connection leaves out frames instead of falling
//! behind.

use std::io::{self, Read, Write};

use flate2::{Compression, read::ZlibDecoder, write::ZlibEncoder};
use runtime_protocol::desktop::Event;
use tokio::{
    io::{
        AsyncBufRead, AsyncBufReadExt, AsyncRead, AsyncReadExt, AsyncWrite, AsyncWriteExt,
        BufReader, split,
    },
    sync::{Mutex, mpsc},
};

use crate::{blocking::blocking, desktop::read_request, network::write_message};

const EVENTS_ON_THE_WAY: usize = 2;
const LONGEST_HEADER: u64 = 64 * 1024;
/// The largest screen that `runtime_worker_vnc` shows.
const MOST_PIXELS: usize = 4096 * 2160;
const LARGEST_EVENT: u64 = LONGEST_HEADER + MOST_PIXELS as u64 * 4;
/// What does not compress grows a little.
const LARGEST_PACKED: u64 = LARGEST_EVENT + 64 * 1024;
const SHOWN: &str = "\n";

/// Passes the events of `viewer` to another machine, and its requests back. Returns once
/// that machine is gone, or once the viewer ended and its last events are sent.
pub async fn send_desktop(
    viewer: impl AsyncRead + AsyncWrite,
    from_machine: impl AsyncRead + Unpin,
    mut to_machine: impl AsyncWrite + Unpin,
) -> io::Result<()> {
    let (from_viewer, mut to_viewer) = split(viewer);
    let mut from_viewer = BufReader::new(from_viewer);
    let mut from_machine = BufReader::new(from_machine);
    let (on_the_way, mut unanswered) = mpsc::channel(EVENTS_ON_THE_WAY);
    let events = async {
        loop {
            let place = on_the_way.reserve().await.map_err(io::Error::other)?;
            let Some(event) = read_event(&mut from_viewer).await? else {
                return Ok(());
            };

            let packed = blocking(move || pack(&event)).await?;
            place.send(());
            let sent = write_message(&mut to_machine, &packed).await;
            sent.map_err(io::Error::other)?;
        }
    };
    let requests = async {
        while let Some(request) = read_request(&mut from_machine).await? {
            if request == SHOWN {
                let _ = unanswered.try_recv();
            } else {
                let _ = to_viewer.write_all(request.as_bytes()).await;
            }
        }

        Ok(())
    };

    tokio::select! {
        result = events => result,
        result = requests => result,
    }
}

/// Gives a client here what [`send_desktop`] sends on the other machine, and passes the
/// client's requests to it. Whatever that machine sends, the client gets whole events,
/// also those it sent before it stopped listening.
pub async fn receive_desktop(
    mut from_client: impl AsyncBufRead + Unpin,
    mut to_client: impl AsyncWrite + Unpin,
    mut from_machine: impl AsyncRead + Unpin,
    to_machine: impl AsyncWrite + Unpin,
) -> io::Result<()> {
    let to_machine = Mutex::new(to_machine);
    let events = async {
        while let Some(packed) = read_packed(&mut from_machine).await? {
            let event = blocking(move || unpack(&packed)).await?;
            let mut rest = event.as_slice();
            if read_event(&mut rest).await?.is_none() || !rest.is_empty() {
                return Err(io::ErrorKind::InvalidData.into());
            }

            to_client.write_all(&event).await?;
            let _ = to_machine.lock().await.write_all(SHOWN.as_bytes()).await;
        }

        Ok(())
    };
    let requests = async {
        while let Some(request) = read_request(&mut from_client).await? {
            if request == SHOWN {
                return Err(io::ErrorKind::InvalidData.into());
            }

            let mut to_machine = to_machine.lock().await;
            let _ = to_machine.write_all(request.as_bytes()).await;
        }

        Ok(())
    };

    tokio::select! {
        result = events => result,
        result = requests => result,
    }
}

/// The next event with its pixels, or `None` at the end.
async fn read_event(from: &mut (impl AsyncBufRead + Unpin)) -> io::Result<Option<Vec<u8>>> {
    let mut event = Vec::new();
    let mut header = (&mut *from).take(LONGEST_HEADER);
    if header.read_until(b'\n', &mut event).await? == 0 {
        return Ok(None);
    }

    let size = match serde_json::from_slice(&event)? {
        Event::Frame { width, height } => usize::from(width) * usize::from(height),
        Event::State { .. } | Event::Error { .. } => 0,
    };
    let length = event.len() + size * 4;
    if size > MOST_PIXELS || !event.ends_with(b"\n") {
        return Err(io::ErrorKind::InvalidData.into());
    }

    let mut pixels = from.take(size as u64 * 4);
    pixels.read_to_end(&mut event).await?;
    if event.len() != length {
        return Err(io::ErrorKind::UnexpectedEof.into());
    }

    Ok(Some(event))
}

/// The next message of [`write_message`], or `None` at the end.
async fn read_packed(from: &mut (impl AsyncRead + Unpin)) -> io::Result<Option<Vec<u8>>> {
    let mut length = Vec::new();
    (&mut *from).take(4).read_to_end(&mut length).await?;
    if length.is_empty() {
        return Ok(None);
    }

    let length = <[u8; 4]>::try_from(length).map_err(|_| io::ErrorKind::UnexpectedEof)?;
    let length = u64::from(u32::from_be_bytes(length));
    if length > LARGEST_PACKED {
        return Err(io::ErrorKind::InvalidData.into());
    }

    let mut packed = Vec::new();
    from.take(length).read_to_end(&mut packed).await?;
    if packed.len() as u64 != length {
        return Err(io::ErrorKind::UnexpectedEof.into());
    }

    Ok(Some(packed))
}

fn pack(event: &[u8]) -> io::Result<Vec<u8>> {
    let mut packed = ZlibEncoder::new(Vec::new(), Compression::fast());
    packed.write_all(event)?;
    packed.finish()
}

fn unpack(packed: &[u8]) -> io::Result<Vec<u8>> {
    let mut event = Vec::new();
    let mut unpacked = ZlibDecoder::new(packed).take(LARGEST_EVENT + 1);
    unpacked.read_to_end(&mut event)?;
    let read = unpacked.get_ref().total_in();
    if event.len() as u64 > LARGEST_EVENT || read != packed.len() as u64 {
        return Err(io::ErrorKind::InvalidData.into());
    }

    Ok(event)
}

#[cfg(test)]
#[allow(clippy::unwrap_used)]
mod tests {
    use std::{
        sync::{
            Arc,
            atomic::{AtomicUsize, Ordering},
        },
        time::Duration,
    };

    use runtime_protocol::desktop::State;
    use tokio::{
        io::{DuplexStream, duplex},
        task::JoinHandle,
        time::{sleep, timeout},
    };

    use super::*;

    const PIPE: usize = 64 * 1024;
    const CONNECTION: usize = 64 * 1024 * 1024;
    /// The paused clock of a test moves on only once nothing else can.
    const SETTLED: Duration = Duration::from_secs(1);
    const START: &[u8] = b"{\"command\":\"start\"}\n";

    fn with_header(event: &Event, pixels: &[u8]) -> Vec<u8> {
        let mut whole = serde_json::to_vec(event).unwrap();
        whole.push(b'\n');
        whole.extend(pixels);
        whole
    }

    /// Larger than any pipe of a test.
    fn frame(color: u8) -> Vec<u8> {
        let size = Event::Frame {
            width: 256,
            height: 256,
        };
        with_header(&size, &[color; 256 * 256 * 4])
    }

    /// Both ends of a desktop that two machines pass on. The connection between them holds
    /// far more than the events of a test.
    fn passed_on() -> ([DuplexStream; 2], [JoinHandle<io::Result<()>>; 2]) {
        let (viewer, at_worker) = duplex(PIPE);
        let (client, at_client) = duplex(PIPE);
        let (worker, other) = duplex(CONNECTION);
        let (from_other, to_other) = split(worker);
        let sending = tokio::spawn(send_desktop(at_worker, from_other, to_other));
        let (from_client, to_client) = split(at_client);
        let (from_worker, to_worker) = split(other);
        let receiving = tokio::spawn(receive_desktop(
            BufReader::new(from_client),
            to_client,
            from_worker,
            to_worker,
        ));
        ([viewer, client], [sending, receiving])
    }

    /// What a client gets from a machine that sends these bytes and then ends.
    async fn received(sent: &[u8]) -> (io::Result<()>, Vec<u8>) {
        let (_client, from_client) = duplex(PIPE);
        let (mut got, mut answers) = (Vec::new(), Vec::new());
        let from_client = BufReader::new(from_client);
        let result = receive_desktop(from_client, &mut got, sent, &mut answers).await;
        (result, got)
    }

    async fn as_message(packed: &[u8]) -> Vec<u8> {
        let mut message = Vec::new();
        write_message(&mut message, packed).await.unwrap();
        message
    }

    #[tokio::test]
    async fn a_client_gets_events_and_sends_requests_as_on_the_same_machine() {
        let ([mut viewer, mut client], _tasks) = passed_on();
        let state = Event::State {
            state: State::Idle,
            has_control: false,
        };
        let sent = [with_header(&state, &[]), frame(7), with_header(&state, &[])].concat();

        let mut got = vec![0; sent.len()];
        let (written, read) = tokio::join!(viewer.write_all(&sent), client.read_exact(&mut got));
        written.unwrap();
        read.unwrap();
        assert!(got == sent);

        client.write_all(START).await.unwrap();
        let mut asked = [0; START.len()];
        viewer.read_exact(&mut asked).await.unwrap();
        assert_eq!(asked, START);
    }

    #[tokio::test(start_paused = true)]
    async fn a_slow_client_holds_up_the_viewer_after_a_few_frames() {
        let ([mut viewer, mut client], _tasks) = passed_on();
        let written = Arc::new(AtomicUsize::new(0));
        let count = written.clone();
        tokio::spawn(async move {
            for color in 0..20 {
                viewer.write_all(&frame(color)).await.unwrap();
                count.fetch_add(1, Ordering::Relaxed);
            }
        });

        sleep(SETTLED).await;
        assert_eq!(written.load(Ordering::Relaxed), EVENTS_ON_THE_WAY);

        for color in 0..20 {
            let wanted = frame(color);
            let mut got = vec![0; wanted.len()];
            client.read_exact(&mut got).await.unwrap();
            assert!(got == wanted, "frame {color} is another one");
        }
    }

    #[tokio::test(start_paused = true)]
    async fn answers_to_nothing_make_no_room_for_more_events() {
        let (mut viewer, at_worker) = duplex(PIPE);
        let (mut machine, worker) = duplex(CONNECTION);
        let (from_machine, to_machine) = split(worker);
        tokio::spawn(send_desktop(at_worker, from_machine, to_machine));
        machine
            .write_all(&SHOWN.repeat(20).into_bytes())
            .await
            .unwrap();
        sleep(SETTLED).await;
        tokio::spawn(async move {
            for color in 0..20 {
                viewer.write_all(&frame(color)).await.unwrap();
            }
        });

        for _ in 0..EVENTS_ON_THE_WAY {
            read_packed(&mut machine).await.unwrap().unwrap();
        }

        let one_more = timeout(SETTLED, read_packed(&mut machine)).await;
        assert!(one_more.is_err());
    }

    #[tokio::test(start_paused = true)]
    async fn a_client_that_still_asks_gets_the_last_events_of_a_viewer_that_ended() {
        let ([mut viewer, mut client], tasks) = passed_on();
        let state = Event::State {
            state: State::Stopped,
            has_control: false,
        };
        let sent = [frame(1), frame(2), with_header(&state, &[])].concat();
        let last = sent.clone();
        tokio::spawn(async move { viewer.write_all(&last).await });
        sleep(SETTLED).await;

        client.write_all(START).await.unwrap();
        sleep(SETTLED).await;

        let mut got = Vec::new();
        client.read_to_end(&mut got).await.unwrap();
        assert!(got == sent);
        for task in tasks {
            task.await.unwrap().unwrap();
        }
    }

    #[tokio::test]
    async fn a_request_to_a_machine_that_no_longer_listens_loses_no_event() {
        let (mut client, at_client) = duplex(PIPE);
        let (from_client, to_client) = split(at_client);
        let sent = as_message(&pack(&frame(7)).unwrap()).await;
        let (to_machine, stopped_listening) = duplex(PIPE);
        drop(stopped_listening);
        client.write_all(START).await.unwrap();

        let from_client = BufReader::new(from_client);
        let passed_on = receive_desktop(from_client, to_client, sent.as_slice(), to_machine);
        let mut got = vec![0; frame(7).len()];
        let (result, read) = tokio::join!(passed_on, client.read_exact(&mut got));

        result.unwrap();
        read.unwrap();
        assert!(got == frame(7));
    }

    #[tokio::test]
    async fn a_desktop_closes_with_its_client() {
        let ([mut viewer, client], tasks) = passed_on();

        drop(client);

        assert_eq!(viewer.read_to_end(&mut Vec::new()).await.unwrap(), 0);
        for task in tasks {
            task.await.unwrap().unwrap();
        }
    }

    #[tokio::test]
    async fn a_client_cannot_answer_for_its_machine() {
        let (_worker, from_worker) = duplex(PIPE);
        let mut passed_on = Vec::new();

        let result = receive_desktop(SHOWN.as_bytes(), Vec::new(), from_worker, &mut passed_on);

        assert_eq!(result.await.unwrap_err().kind(), io::ErrorKind::InvalidData);
        assert!(passed_on.is_empty());
    }

    #[tokio::test]
    async fn a_client_gets_nothing_of_a_damaged_event() {
        let whole = pack(&frame(7)).unwrap();
        let mut damaged = whole.clone();
        let middle = damaged.len() / 2;
        damaged[middle] ^= 0xff;
        let cut_off = &whole[..middle];
        let size = Event::Frame {
            width: 2,
            height: 2,
        };
        let too_few = pack(&with_header(&size, &[7; 15])).unwrap();
        let too_many = pack(&with_header(&size, &[7; 17])).unwrap();
        let empty = pack(&[]).unwrap();
        let more = [whole.as_slice(), &[7]].concat();

        for packed in [
            damaged.as_slice(),
            cut_off,
            &too_few,
            &too_many,
            &empty,
            &more,
        ] {
            let (result, got) = received(&as_message(packed).await).await;
            assert!(result.is_err());
            assert!(got.is_empty());
        }

        let (result, got) = received(&as_message(&whole).await).await;
        result.unwrap();
        assert!(got == frame(7));
    }

    #[tokio::test]
    async fn a_message_that_is_too_long_or_cut_off_is_refused() {
        let too_long = u32::try_from(LARGEST_PACKED + 1).unwrap().to_be_bytes();
        let (result, _) = received(&too_long).await;
        assert_eq!(result.unwrap_err().kind(), io::ErrorKind::InvalidData);

        let whole = as_message(&pack(&frame(7)).unwrap()).await;
        for length in [2, 4, whole.len() - 1] {
            let (result, got) = received(&whole[..length]).await;
            assert_eq!(result.unwrap_err().kind(), io::ErrorKind::UnexpectedEof);
            assert!(got.is_empty());
        }
    }

    #[tokio::test]
    async fn an_event_with_too_large_a_screen_or_header_is_refused() {
        let too_large = Event::Frame {
            width: 4097,
            height: 2160,
        };
        let around = serde_json::to_vec(&Event::Error {
            message: String::new(),
        });
        let too_long = Event::Error {
            message: "a".repeat(LONGEST_HEADER as usize - around.unwrap().len()),
        };

        for event in [too_large, too_long] {
            let refused = read_event(&mut with_header(&event, &[]).as_slice()).await;
            assert_eq!(refused.unwrap_err().kind(), io::ErrorKind::InvalidData);
        }
    }

    #[test]
    fn an_event_that_unpacks_to_too_much_is_refused() {
        let largest = vec![0; LARGEST_EVENT as usize];
        let too_large = vec![0; largest.len() + 1];

        assert!(unpack(&pack(&largest).unwrap()).is_ok());
        assert!(unpack(&pack(&too_large).unwrap()).is_err());
    }
}
