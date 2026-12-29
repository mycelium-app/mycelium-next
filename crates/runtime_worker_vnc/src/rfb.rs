use std::{io, time::Duration};

use tokio::{
    io::{AsyncReadExt, AsyncWriteExt},
    net::UnixStream,
    sync::{mpsc, oneshot, watch},
    time::{MissedTickBehavior, interval, timeout},
};

use runtime_protocol::desktop::Frame;

pub(crate) type Write = (Vec<u8>, oneshot::Sender<()>);

pub(crate) async fn run(
    socket: UnixStream,
    frames: watch::Sender<Option<Frame>>,
    input: mpsc::Receiver<Write>,
) -> io::Result<()> {
    use io::ErrorKind::{BrokenPipe, ConnectionReset, TimedOut, UnexpectedEof};

    show(socket, frames, input).await.map_err(|error| {
        let reason = match error.kind() {
            BrokenPipe | ConnectionReset | UnexpectedEof => "its screen closed the connection",
            TimedOut => "its screen stopped answering",
            _ => return error,
        };

        io::Error::new(error.kind(), reason)
    })
}

async fn show(
    mut socket: UnixStream,
    frames: watch::Sender<Option<Frame>>,
    mut input: mpsc::Receiver<Write>,
) -> io::Result<()> {
    let invalid = || io::Error::new(io::ErrorKind::InvalidData, "its screen sent invalid data");
    let mut version = [0; 12];
    socket.read_exact(&mut version).await?;

    if &version != b"RFB 003.008\n" {
        return Err(io::Error::other(
            "its screen uses an unsupported version of VNC",
        ));
    }

    socket.write_all(&version).await?;
    let mut security = vec![0; socket.read_u8().await? as usize];
    socket.read_exact(&mut security).await?;

    if !security.contains(&1) {
        return Err(io::Error::other("its screen asks for a sign-in"));
    }

    socket.write_u8(1).await?;

    if socket.read_u32().await? != 0 {
        return Err(io::Error::other("its screen refused the connection"));
    }

    socket.write_u8(1).await?;
    let width = socket.read_u16().await?;
    let height = socket.read_u16().await?;
    let size = usize::from(width) * usize::from(height);

    if size == 0 || size > 4096 * 2160 {
        let problem = format!("its screen size of {width} by {height} is not supported");
        return Err(io::Error::other(problem));
    }

    let mut format = [0; 16];
    socket.read_exact(&mut format).await?;
    let name = socket.read_u32().await?;

    if name > 65536 {
        return Err(invalid());
    }

    socket.read_exact(&mut vec![0; name as usize]).await?;
    socket
        .write_all(&[
            0, 0, 0, 0, 32, 24, 0, 1, 0, 255, 0, 255, 0, 255, 0, 8, 16, 0, 0, 0, 2, 0, 0, 1, 0, 0,
            0, 0,
        ])
        .await?;
    let mut request = [3, 0, 0, 0, 0, 0, 0, 0, 0, 0];
    request[6..8].copy_from_slice(&width.to_be_bytes());
    request[8..].copy_from_slice(&height.to_be_bytes());
    let (mut reader, mut writer) = socket.split();
    let mut pixels = vec![0; size * 4];
    let mut cadence = interval(Duration::from_millis(50));
    cadence.set_missed_tick_behavior(MissedTickBehavior::Delay);

    loop {
        let update = async {
            loop {
                match reader.read_u8().await? {
                    0 => break,
                    2 => continue,
                    3 => {
                        let mut padding = [0; 3];
                        reader.read_exact(&mut padding).await?;
                        let length = reader.read_u32().await?;
                        let mut text = (&mut reader).take(length.into());
                        tokio::io::copy(&mut text, &mut tokio::io::sink()).await?;
                    }
                    _ => return Err(invalid()),
                }
            }

            reader.read_u8().await?;
            let count = reader.read_u16().await?;

            for _ in 0..count {
                let x = reader.read_u16().await?;
                let y = reader.read_u16().await?;
                let w = reader.read_u16().await?;
                let h = reader.read_u16().await?;
                let encoding = reader.read_u32().await?;

                if encoding != 0
                    || x > width
                    || y > height
                    || w > width - x
                    || h > height - y
                    || w == 0
                    || h == 0
                {
                    return Err(invalid());
                }

                for row in y..y + h {
                    let start = (usize::from(row) * usize::from(width) + usize::from(x)) * 4;
                    let line = &mut pixels[start..start + usize::from(w) * 4];
                    reader.read_exact(line).await?;

                    for alpha in line.iter_mut().skip(3).step_by(4) {
                        *alpha = 255;
                    }
                }
            }

            frames.send_replace(Some(Frame {
                width,
                height,
                pixels: pixels.as_slice().into(),
            }));
            Ok::<_, io::Error>(())
        };

        let receive = async {
            cadence.tick().await;
            update.await
        };
        tokio::pin!(receive);
        let refresh = tokio::time::sleep(Duration::from_secs(5));
        tokio::pin!(refresh);
        timeout(Duration::from_secs(5), writer.write_all(&request)).await??;

        loop {
            tokio::select! {
                result = &mut receive => {
                    result?;
                    request[1] = 1;
                    break;
                }
                _ = &mut refresh => {
                    if request[1] == 0 {
                        return Err(io::ErrorKind::TimedOut.into());
                    }

                    request[1] = 0;
                    timeout(Duration::from_secs(5),writer.write_all(&request)).await??;
                    refresh.as_mut().reset(tokio::time::Instant::now()+Duration::from_secs(5));
                }
                message = input.recv() => {
                    let Some((bytes, done)) = message else {return Ok(())};
                    timeout(Duration::from_secs(5),writer.write_all(&bytes)).await??;
                    let _ = done.send(());
                }
            }
        }
    }
}
