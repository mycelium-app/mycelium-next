use std::env;

use anyhow::{Context, bail};
use tokio::{
    io::{AsyncReadExt, AsyncWriteExt, copy, stdin, stdout},
    net::TcpStream,
};

/// Joins stdin and stdout to `host` through the sandbox's proxy, for programs
/// such as `ssh` that do not use a proxy themselves.
#[tokio::main(flavor = "current_thread")]
pub async fn run(host: &str, port: u16) -> anyhow::Result<()> {
    let proxy = env::var("HTTPS_PROXY").context("this command may not reach any site")?;
    let proxy = proxy
        .strip_prefix("http://")
        .context("the sandbox's proxy has an unknown address")?;
    let (login, address) = proxy
        .trim_end_matches('/')
        .rsplit_once('@')
        .context("the sandbox's proxy has no password")?;
    let (_, password) = login
        .split_once(':')
        .context("the sandbox's proxy has no password")?;
    let mut stream = TcpStream::connect(address).await?;
    let request = format!(
        "CONNECT {host}:{port} HTTP/1.1\r\nHost: {host}:{port}\r\nProxy-Authorization: Bearer {password}\r\n\r\n"
    );
    stream.write_all(request.as_bytes()).await?;
    let mut head = Vec::new();
    while !head.ends_with(b"\r\n\r\n") {
        head.push(stream.read_u8().await.context("the proxy hung up")?);
    }

    let status = String::from_utf8_lossy(&head);
    if status.split(' ').nth(1) != Some("200") {
        bail!("{host}:{port} may not be reached or did not answer");
    }

    let (mut from_site, mut to_site) = stream.into_split();
    tokio::spawn(async move {
        copy(&mut stdin(), &mut to_site).await?;
        to_site.shutdown().await
    });
    let mut output = stdout();
    let copied = copy(&mut from_site, &mut output).await;
    let result = copied.and(output.flush().await);
    if let Err(error) = &result {
        eprintln!("runtime_sandbox: the connection to {host} broke: {error}");
    }

    // A read of stdin cannot be cancelled, and would keep the program running.
    std::process::exit(i32::from(result.is_err()))
}
