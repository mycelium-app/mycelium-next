//! What lets this proxy answer an agent's Git as a Git server, and its `bao` as OpenBao.

use std::{
    collections::BTreeSet,
    fs::{self, OpenOptions},
    io::{self, Write},
    net::{IpAddr, Ipv4Addr, Ipv6Addr},
    os::unix::fs::OpenOptionsExt,
    path::PathBuf,
    sync::{Arc, Mutex, PoisonError},
};

use rcgen::{
    BasicConstraints, CertificateParams, CidrSubnet, DistinguishedName, DnType,
    ExtendedKeyUsagePurpose, GeneralSubtree, IsCa, Issuer, KeyPair, KeyUsagePurpose,
    NameConstraints, date_time_ymd,
};
use reqwest::Url;
use rustls::{
    ServerConfig,
    crypto::aws_lc_rs,
    pki_types::{PrivateKeyDer, PrivatePkcs8KeyDer},
    version::{TLS12, TLS13},
};
use serde::{Deserialize, Serialize};

#[derive(Debug, thiserror::Error)]
pub enum AuthorityError {
    #[error(
        "the address of a Git server or of OpenBao has to start with https:// and have no login and no path, such as https://git.example.com"
    )]
    Address,
    #[error("cannot make a certificate for Git or OpenBao")]
    Certificate(#[from] rcgen::Error),
    #[error("cannot make a certificate for Git or OpenBao")]
    Tls(#[from] rustls::Error),
    #[error("cannot save the certificate for Git or OpenBao")]
    File(#[from] io::Error),
}

/// Kept in one file that only this user can read.
#[derive(Clone, Serialize, Deserialize)]
struct Saved {
    /// Each with its port, such as `git.example.com:443`.
    servers: BTreeSet<String>,
    certificate: String,
    key: String,
}

/// Makes certificates that count for the hosts of one kind of server of the network only:
/// its Git servers, or its OpenBao.
pub struct Authority {
    file: PathBuf,
    saved: Mutex<Option<Saved>>,
}

impl Authority {
    /// A file that cannot be read is made again once the server names the addresses.
    pub fn open(file: PathBuf) -> Self {
        let saved = fs::read(&file)
            .ok()
            .and_then(|text| serde_json::from_slice(&text).ok());

        Self {
            file,
            saved: Mutex::new(saved),
        }
    }

    /// Answers with the certificate that the agent's program has to trust.
    pub fn use_servers(&self, addresses: &BTreeSet<String>) -> Result<String, AuthorityError> {
        let mut servers = BTreeSet::new();
        for address in addresses {
            servers.insert(origin_of(&https(address)?)?);
        }

        let mut saved = self.saved.lock().unwrap_or_else(PoisonError::into_inner);
        if let Some(saved) = saved.as_ref().filter(|saved| saved.servers == servers) {
            return Ok(saved.certificate.clone());
        }

        let key = match saved.as_ref() {
            Some(saved) => KeyPair::from_pem(&saved.key)?,
            None => KeyPair::generate()?,
        };
        let certificate = parameters(&servers)?.self_signed(&key)?.pem();
        let new = Saved {
            servers,
            certificate: certificate.clone(),
            key: key.serialize_pem(),
        };
        self.save(&new)?;
        *saved = Some(new);

        Ok(certificate)
    }

    fn save(&self, saved: &Saved) -> Result<(), AuthorityError> {
        let unfinished = self.file.with_added_extension("new");
        match fs::remove_file(&unfinished) {
            Err(error) if error.kind() != io::ErrorKind::NotFound => return Err(error.into()),
            _ => {}
        }

        let text = serde_json::to_vec(saved).map_err(io::Error::from)?;
        let mut file = OpenOptions::new()
            .write(true)
            .create_new(true)
            .mode(0o600)
            .open(&unfinished)?;
        file.write_all(&text)?;
        file.sync_all()?;
        fs::rename(unfinished, &self.file)?;

        Ok(())
    }

    /// Whether this is the address of one of the network's servers.
    pub fn knows(&self, address: &Url) -> bool {
        let saved = self.saved.lock().unwrap_or_else(PoisonError::into_inner);
        let server = origin_of(address).ok();

        server.is_some_and(|server| {
            saved
                .as_ref()
                .is_some_and(|saved| saved.servers.contains(&server))
        })
    }

    /// `None` if `server`, such as `git.example.com:443`, is not one of the network's.
    pub fn answer_as(&self, server: &str) -> Result<Option<Arc<ServerConfig>>, AuthorityError> {
        let saved = self.saved.lock().unwrap_or_else(PoisonError::into_inner);
        let Some(saved) = saved
            .as_ref()
            .filter(|saved| saved.servers.contains(server))
        else {
            return Ok(None);
        };

        let issuer = Issuer::new(parameters(&saved.servers)?, KeyPair::from_pem(&saved.key)?);
        let mut parameters = CertificateParams::new([host_of(server).to_owned()])?;
        parameters.distinguished_name = DistinguishedName::new();
        parameters.not_before = date_time_ymd(2026, 1, 1);
        parameters.not_after = date_time_ymd(2049, 12, 31);
        parameters.use_authority_key_identifier_extension = true;
        parameters.extended_key_usages = vec![ExtendedKeyUsagePurpose::ServerAuth];
        let key = KeyPair::generate()?;
        let certificate = parameters.signed_by(&key, &issuer)?;
        let key = PrivateKeyDer::from(PrivatePkcs8KeyDer::from(key.serialize_der()));
        let mut config =
            ServerConfig::builder_with_provider(Arc::new(aws_lc_rs::default_provider()))
                .with_protocol_versions(&[&TLS12, &TLS13])?
                .with_no_client_auth()
                .with_single_cert(vec![certificate.der().clone()], key)?;
        config.alpn_protocols = vec![b"http/1.1".to_vec()];

        Ok(Some(Arc::new(config)))
    }
}

/// The address of a whole server. Nothing is sent to it without encryption.
pub fn https(address: &str) -> Result<Url, AuthorityError> {
    let address = Url::parse(address).map_err(|_| AuthorityError::Address)?;
    let is_plain = address.scheme() == "https"
        && address.username().is_empty()
        && address.password().is_none()
        && address.path() == "/"
        && address.query().is_none()
        && address.fragment().is_none();

    if is_plain {
        Ok(address)
    } else {
        Err(AuthorityError::Address)
    }
}

fn origin_of(address: &Url) -> Result<String, AuthorityError> {
    let host = address.host_str().ok_or(AuthorityError::Address)?;
    let port = address
        .port_or_known_default()
        .ok_or(AuthorityError::Address)?;

    Ok(format!("{host}:{port}"))
}

/// Without the port and without the brackets of an IPv6 address.
fn host_of(server: &str) -> &str {
    let host = server.rsplit_once(':').map_or(server, |(host, _)| host);

    host.trim_start_matches('[').trim_end_matches(']')
}

/// A kind of name without any limit would be free to use, so each has one.
fn parameters(servers: &BTreeSet<String>) -> Result<CertificateParams, AuthorityError> {
    let mut names = Vec::new();
    let mut addresses = Vec::new();
    for host in servers.iter().map(|server| host_of(server)) {
        match host.parse::<IpAddr>() {
            Ok(address) => {
                let whole = if address.is_ipv4() { 32 } else { 128 };
                addresses.push(GeneralSubtree::IpAddress(CidrSubnet::from_addr_prefix(
                    address, whole,
                )));
            }
            Err(_) => names.push(GeneralSubtree::DnsName(host.to_owned())),
        }
    }

    if names.is_empty() {
        names.push(GeneralSubtree::DnsName("nothing.invalid".to_owned()));
    }

    let mut excluded = Vec::new();
    for any in [
        IpAddr::V4(Ipv4Addr::UNSPECIFIED),
        IpAddr::V6(Ipv6Addr::UNSPECIFIED),
    ] {
        let is_used = servers.iter().any(|server| {
            let host = host_of(server).parse::<IpAddr>();
            host.is_ok_and(|host| host.is_ipv4() == any.is_ipv4())
        });
        if !is_used {
            excluded.push(GeneralSubtree::IpAddress(CidrSubnet::from_addr_prefix(
                any, 0,
            )));
        }
    }

    names.append(&mut addresses);
    let mut parameters = CertificateParams::default();
    parameters.distinguished_name = DistinguishedName::new();
    parameters
        .distinguished_name
        .push(DnType::CommonName, "Mycelium Runtime on this machine");
    parameters.not_before = date_time_ymd(2026, 1, 1);
    parameters.not_after = date_time_ymd(2049, 12, 31);
    parameters.is_ca = IsCa::Ca(BasicConstraints::Constrained(0));
    parameters.key_usages = vec![KeyUsagePurpose::KeyCertSign];
    parameters.name_constraints = Some(NameConstraints {
        permitted_subtrees: names,
        excluded_subtrees: excluded,
    });

    Ok(parameters)
}
