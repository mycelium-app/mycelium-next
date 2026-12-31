use std::{fs, os::unix::fs::PermissionsExt, path::Path};

use rcgen::{CertificateParams, DnType, Issuer, KeyPair};
use runtime_proxy::messages::{Command, Reply, git::Servers};
use serde_json::Value;
use tokio::{
    io::{AsyncReadExt, AsyncWriteExt},
    net::{TcpListener, TcpStream},
};

use crate::support::{ADDRESS, Internet, Machine, PASS, git, tls};

/// What the proxy's own key could sign if it were used for other hosts.
fn certificate_for(machine: &Machine, host: &str) -> (rcgen::Certificate, KeyPair) {
    let saved = fs::read(machine.folder.path().join("proxy.git")).unwrap();
    let saved: Value = serde_json::from_slice(&saved).unwrap();
    let mut authority = CertificateParams::default();
    authority.distinguished_name = rcgen::DistinguishedName::new();
    authority
        .distinguished_name
        .push(DnType::CommonName, "Mycelium Runtime on this machine");
    let key = KeyPair::from_pem(saved["key"].as_str().unwrap()).unwrap();
    let issuer = Issuer::new(authority, key);
    let key = KeyPair::generate().unwrap();
    let mut parameters = CertificateParams::new([host.to_owned()]).unwrap();
    parameters.distinguished_name = rcgen::DistinguishedName::new();

    (parameters.signed_by(&key, &issuer).unwrap(), key)
}

/// What Git says about a server with this certificate if it trusts the proxy's for
/// every address.
async fn git_at(machine: &Machine, folder: &Path, host: &str) -> String {
    let (certificate, key) = certificate_for(machine, host);
    let tls = tls(certificate.der().clone(), &key);
    let listener = TcpListener::bind(("127.0.0.1", 0)).await.unwrap();
    let port = listener.local_addr().unwrap().port();
    let server = tokio::spawn(async move {
        while let Ok((stream, _)) = listener.accept().await {
            let Ok(mut stream) = tls.accept(stream).await else {
                continue;
            };
            let mut bytes = [0; 4096];
            let _ = stream.read(&mut bytes).await;
            let reply = b"HTTP/1.1 418 Reached\r\nConnection: close\r\nContent-Length: 0\r\n\r\n";
            let _ = stream.write_all(reply).await;
            let _ = stream.shutdown().await;
        }
    });
    let resolve = format!("http.curloptResolve={host}:{port}:127.0.0.1");
    let output = git(folder)
        .env("GIT_SSL_CAINFO", machine.certificate())
        .args(["-c", &resolve, "ls-remote"])
        .arg(format!("https://{host}:{port}/sam/harvest.git"))
        .output()
        .await
        .unwrap();
    server.abort();

    String::from_utf8(output.stderr).unwrap()
}

async fn openssl_accepts(machine: &Machine, host: &str) -> bool {
    let (certificate, _) = certificate_for(machine, host);
    let file = machine.folder.path().join("shown.pem");
    fs::write(&file, certificate.pem()).unwrap();
    let mut openssl = tokio::process::Command::new("openssl");
    let output = openssl
        .args(["verify", "-CAfile"])
        .arg(machine.certificate())
        .arg(file)
        .output()
        .await
        .unwrap();

    output.status.success()
}

#[tokio::test]
async fn the_certificate_counts_only_for_the_hosts_of_git_servers() {
    let internet = Internet::start().await;
    let orion = Machine::control_plane(&internet).await;
    let folder = tempfile::tempdir().unwrap();
    let shown = git_at(&orion, folder.path(), "git.example.com").await;
    assert!(shown.contains("418"), "{shown}");
    assert!(openssl_accepts(&orion, "git.example.com").await);
    for host in ["git.example.org", "example.com", "127.0.0.1", "::1"] {
        assert!(!openssl_accepts(&orion, host).await, "{host}");
    }

    for host in ["git.example.org", "example.com", "127.0.0.1"] {
        let shown = git_at(&orion, folder.path(), host).await;
        assert!(shown.contains("certificate"), "{host}: {shown}");
        assert!(!shown.contains("418"), "{host}: {shown}");
    }

    orion.use_servers(&["https://192.0.2.7:8443"]).await;
    assert!(openssl_accepts(&orion, "192.0.2.7").await);
    for host in ["192.0.2.8", "git.example.com", "::1"] {
        assert!(!openssl_accepts(&orion, host).await, "{host}");
    }
}

#[tokio::test]
async fn the_certificate_stays_the_same_until_the_hosts_change() {
    let internet = Internet::start().await;
    let mut orion = Machine::control_plane(&internet).await;
    let first = orion.use_servers(&[ADDRESS]).await;
    orion.restart(&internet).await;
    assert_eq!(connect(&orion, "git.example.com:443", PASS).await, "200");
    assert_eq!(orion.use_servers(&[ADDRESS]).await, first);
    let private = orion.folder.path().join("proxy.git");
    let mode = fs::metadata(private).unwrap().permissions().mode();
    assert_eq!(mode & 0o777, 0o600);

    let second = orion
        .use_servers(&[ADDRESS, "https://git.example.org:8443"])
        .await;
    assert_ne!(second, first);
    assert!(!second.contains("PRIVATE"));
}

async fn connect(machine: &Machine, server: &str, pass: &str) -> String {
    use base64::{Engine, prelude::BASE64_STANDARD};

    let mut stream = TcpStream::connect(("127.0.0.1", machine.port))
        .await
        .unwrap();
    let login = BASE64_STANDARD.encode(format!("chat:{pass}"));
    let request = format!(
        "CONNECT {server} HTTP/1.1\r\nHost: {server}\r\nProxy-Authorization: Basic {login}\r\n\r\n"
    );
    stream.write_all(request.as_bytes()).await.unwrap();
    let mut reply = [0; 12];
    stream.read_exact(&mut reply).await.unwrap();

    String::from_utf8(reply[9..].to_vec()).unwrap()
}

#[tokio::test]
async fn only_git_servers_can_be_reached_and_only_with_a_pass() {
    let internet = Internet::start().await;
    let orion = Machine::control_plane(&internet).await;
    assert_eq!(connect(&orion, "git.example.com:443", PASS).await, "200");
    assert_eq!(connect(&orion, "GIT.example.com:443", PASS).await, "200");
    assert_eq!(connect(&orion, "git.example.com:443", "").await, "407");
    for server in [
        "git.example.com:80",
        "git.example.com:22",
        "git.example.org:443",
        "a.git.example.com:443",
        "127.0.0.1:443",
    ] {
        assert_eq!(connect(&orion, server, PASS).await, "403", "{server}");
    }

    orion.use_servers(&["https://git.example.org"]).await;
    assert_eq!(connect(&orion, "git.example.org:443", PASS).await, "200");
    assert_eq!(connect(&orion, "git.example.com:443", PASS).await, "403");
    assert!(orion.asked().is_empty());
}

#[tokio::test]
async fn an_address_that_is_not_encrypted_or_has_a_login_is_refused() {
    let internet = Internet::start().await;
    let orion = Machine::control_plane(&internet).await;
    for address in [
        "http://git.example.com",
        "git.example.com",
        "https://git.example.com/gitlab",
        "https://sam:made-up@git.example.com",
        "https://git.example.com?private_token=made-up",
    ] {
        let servers = Servers([address.to_owned()].into());
        let reply = orion.command(Command::UseGitServers(servers)).await;
        let Reply::Failed { reason } = reply else {
            panic!("{address}: {reply:?}");
        };
        assert!(!reason.contains("made-up"));
    }
}

#[tokio::test]
async fn a_git_server_with_a_false_certificate_is_not_asked() {
    let internet = Internet::start().await;
    let orion = Machine::control_plane(&internet).await;
    orion.use_servers(&["https://git.example.org"]).await;
    let address = "https://git.example.org/studio/harbour/info/refs?service=git-upload-pack";
    let reply = orion.client().get(address).send().await.unwrap();
    assert_eq!(reply.status(), 502);
    assert!(internet.calls.lock().unwrap().is_empty());
}
