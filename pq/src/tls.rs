//! TLS key exchange checks (feature `tls`).
//!
//! Helios talks to its consensus and execution RPCs over HTTPS. Anyone who records that traffic
//! today could decrypt it later with a large enough quantum computer, and RPC traffic says a lot
//! about which addresses and contracts a user cares about. Hybrid key exchange
//! (X25519MLKEM768) closes that gap for the transport. It does nothing for the authenticity of
//! the certificates, which are still classical.

use std::{fmt, str::FromStr, sync::Arc};

use rustls::{
    crypto::{aws_lc_rs, CryptoProvider, SupportedKxGroup},
    pki_types::ServerName,
    ClientConfig, NamedGroup, ProtocolVersion, RootCertStore,
};
use tokio::net::TcpStream;
use tokio_rustls::TlsConnector;

/// Which key exchange groups to offer.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum PqTlsPolicy {
    /// Offer X25519MLKEM768 first, but fall back to classical groups.
    #[default]
    Prefer,
    /// Offer only X25519MLKEM768. Servers without it will fail the handshake.
    Require,
}

impl FromStr for PqTlsPolicy {
    type Err = String;
    fn from_str(s: &str) -> Result<Self, Self::Err> {
        match s {
            "prefer" => Ok(Self::Prefer),
            "require" => Ok(Self::Require),
            other => Err(format!(
                "unknown PQ TLS policy `{other}` (use prefer or require)"
            )),
        }
    }
}

impl fmt::Display for PqTlsPolicy {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(match self {
            Self::Prefer => "prefer",
            Self::Require => "require",
        })
    }
}

/// Key exchange groups for `policy`, in preference order.
pub fn kx_groups(policy: PqTlsPolicy) -> Vec<&'static dyn SupportedKxGroup> {
    match policy {
        PqTlsPolicy::Prefer => vec![
            aws_lc_rs::kx_group::X25519MLKEM768,
            aws_lc_rs::kx_group::X25519,
            aws_lc_rs::kx_group::SECP256R1,
            aws_lc_rs::kx_group::SECP384R1,
        ],
        PqTlsPolicy::Require => vec![aws_lc_rs::kx_group::X25519MLKEM768],
    }
}

/// The aws-lc-rs provider restricted to the groups for `policy`.
pub fn crypto_provider(policy: PqTlsPolicy) -> CryptoProvider {
    CryptoProvider {
        kx_groups: kx_groups(policy),
        ..aws_lc_rs::default_provider()
    }
}

/// Mozilla's root store, as shipped by `webpki-roots`.
pub fn webpki_roots() -> RootCertStore {
    RootCertStore {
        roots: webpki_roots::TLS_SERVER_ROOTS.to_vec(),
    }
}

/// A rustls client config for `policy`. ML-KEM groups only exist in TLS 1.3, so `Require`
/// also drops TLS 1.2.
pub fn client_config(policy: PqTlsPolicy, roots: RootCertStore) -> Result<ClientConfig, TlsError> {
    let versions: &[&rustls::SupportedProtocolVersion] = match policy {
        PqTlsPolicy::Prefer => rustls::ALL_VERSIONS,
        PqTlsPolicy::Require => &[&rustls::version::TLS13],
    };
    Ok(
        ClientConfig::builder_with_provider(Arc::new(crypto_provider(policy)))
            .with_protocol_versions(versions)?
            .with_root_certificates(roots)
            .with_no_client_auth(),
    )
}

/// A `reqwest` client builder that uses rustls with the key exchange groups for `policy`,
/// instead of the platform TLS library.
///
/// On Linux, Helios' default (native-tls with the vendored OpenSSL 3.5) already offers
/// X25519MLKEM768, but macOS and Windows use the system TLS stacks, which may not. Going through
/// rustls gives the same behaviour everywhere and makes `Require` possible.
pub fn reqwest_client_builder(
    policy: PqTlsPolicy,
    roots: RootCertStore,
) -> Result<reqwest::ClientBuilder, TlsError> {
    let mut config = client_config(policy, roots)?;
    config.alpn_protocols = vec![b"h2".to_vec(), b"http/1.1".to_vec()];
    Ok(reqwest::Client::builder().use_preconfigured_tls(config))
}

/// Same as [`reqwest_client_builder`], for the reqwest major that alloy (and so Helios'
/// execution RPC) uses.
pub fn alloy_reqwest_client_builder(
    policy: PqTlsPolicy,
    roots: RootCertStore,
) -> Result<reqwest_alloy::ClientBuilder, TlsError> {
    let mut config = client_config(policy, roots)?;
    config.alpn_protocols = vec![b"h2".to_vec(), b"http/1.1".to_vec()];
    Ok(reqwest_alloy::Client::builder().tls_backend_preconfigured(config))
}

/// What a handshake ended up using.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct HandshakeInfo {
    pub version: String,
    pub kx_group: String,
    /// Whether the key exchange included ML-KEM.
    pub post_quantum: bool,
}

impl fmt::Display for HandshakeInfo {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(
            f,
            "{} with {} ({})",
            self.version,
            self.kx_group,
            if self.post_quantum {
                "hybrid post-quantum"
            } else {
                "classical"
            }
        )
    }
}

/// Errors from [`probe`].
#[derive(Debug, thiserror::Error)]
pub enum TlsError {
    #[error("invalid URL: {0}")]
    Url(String),
    #[error("TLS setup: {0}")]
    Rustls(#[from] rustls::Error),
    #[error("{0}")]
    Io(#[from] std::io::Error),
}

/// Connects to `url` (https only), completes a TLS handshake and reports the negotiated version
/// and key exchange group. No HTTP request is sent.
pub async fn probe(
    url: &str,
    policy: PqTlsPolicy,
    roots: RootCertStore,
) -> Result<HandshakeInfo, TlsError> {
    let url = url::Url::parse(url).map_err(|e| TlsError::Url(e.to_string()))?;
    if url.scheme() != "https" {
        return Err(TlsError::Url(format!(
            "expected https, got {}",
            url.scheme()
        )));
    }
    let host = url
        .host_str()
        .ok_or_else(|| TlsError::Url("missing host".into()))?
        .trim_start_matches('[')
        .trim_end_matches(']')
        .to_owned();
    let port = url.port_or_known_default().unwrap_or(443);
    let name = ServerName::try_from(host.clone()).map_err(|e| TlsError::Url(e.to_string()))?;

    let connector = TlsConnector::from(Arc::new(client_config(policy, roots)?));
    let tcp = TcpStream::connect((host.as_str(), port)).await?;
    let tls = connector.connect(name, tcp).await?;
    let (_, conn) = tls.get_ref();

    let group = conn.negotiated_key_exchange_group().map(|g| g.name());
    Ok(HandshakeInfo {
        version: conn
            .protocol_version()
            .map(version_name)
            .unwrap_or_else(|| "unknown".into()),
        kx_group: group.map(group_name).unwrap_or_else(|| "unknown".into()),
        post_quantum: group.is_some_and(is_post_quantum),
    })
}

/// Whether `group` is a hybrid or pure ML-KEM group.
pub fn is_post_quantum(group: NamedGroup) -> bool {
    matches!(
        group,
        NamedGroup::X25519MLKEM768 | NamedGroup::MLKEM768 | NamedGroup::MLKEM1024
    ) || matches!(u16::from(group), 0x11eb | 0x11ed) // SecP256r1MLKEM768, SecP384r1MLKEM1024
}

fn group_name(group: NamedGroup) -> String {
    match group {
        NamedGroup::X25519MLKEM768 => "X25519MLKEM768".into(),
        NamedGroup::X25519 => "X25519".into(),
        NamedGroup::secp256r1 => "secp256r1".into(),
        NamedGroup::secp384r1 => "secp384r1".into(),
        other => format!("{other:?}"),
    }
}

fn version_name(v: ProtocolVersion) -> String {
    match v {
        ProtocolVersion::TLSv1_3 => "TLSv1.3".into(),
        ProtocolVersion::TLSv1_2 => "TLSv1.2".into(),
        other => format!("{other:?}"),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn policy_round_trips() {
        for p in [PqTlsPolicy::Prefer, PqTlsPolicy::Require] {
            assert_eq!(p.to_string().parse::<PqTlsPolicy>().unwrap(), p);
        }
        assert!("always".parse::<PqTlsPolicy>().is_err());
    }

    #[test]
    fn require_offers_only_the_hybrid_group() {
        let names: Vec<_> = kx_groups(PqTlsPolicy::Require)
            .iter()
            .map(|g| g.name())
            .collect();
        assert_eq!(names, [NamedGroup::X25519MLKEM768]);
        assert_eq!(
            kx_groups(PqTlsPolicy::Prefer)[0].name(),
            NamedGroup::X25519MLKEM768
        );
    }
}
