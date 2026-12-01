//! TLS client configuration (rustls with the ring provider and the
//! webpki-roots trust store) and extraction of [`SecurityInfo`].

use std::sync::Arc;

use rustls::client::ClientConnection;
use rustls::pki_types::CertificateDer;
use rustls::{ClientConfig, HandshakeKind, ProtocolVersion, RootCertStore};

use crate::error::NetError;
use crate::response::SecurityInfo;
use crate::x509::parse_certificate;

/// ALPN protocol identifiers we offer, in preference order (RFC 7301).
pub(crate) const ALPN_H2: &[u8] = b"h2";
pub(crate) const ALPN_HTTP11: &[u8] = b"http/1.1";

/// Builds the shared client configuration: TLS 1.2 and 1.3 with rustls'
/// safe defaults, Mozilla's root program (webpki-roots) plus any extra DER
/// roots, ALPN `h2` then `http/1.1`, SNI, and session resumption.
pub(crate) fn client_config(extra_roots_der: &[Vec<u8>]) -> Result<Arc<ClientConfig>, NetError> {
    let mut roots = RootCertStore {
        roots: webpki_roots::TLS_SERVER_ROOTS.to_vec(),
    };
    for der in extra_roots_der {
        roots
            .add(CertificateDer::from(der.clone()))
            .map_err(|e| NetError::Tls {
                host: "<configuration>".into(),
                message: format!("invalid additional root certificate: {e}"),
            })?;
    }
    let provider = Arc::new(rustls::crypto::ring::default_provider());
    let mut config = ClientConfig::builder_with_provider(provider)
        .with_safe_default_protocol_versions()
        .map_err(|e| NetError::Tls {
            host: "<configuration>".into(),
            message: e.to_string(),
        })?
        .with_root_certificates(roots)
        .with_no_client_auth();
    config.alpn_protocols = vec![ALPN_H2.to_vec(), ALPN_HTTP11.to_vec()];
    Ok(Arc::new(config))
}

fn protocol_name(version: ProtocolVersion) -> String {
    match version {
        ProtocolVersion::TLSv1_3 => "TLSv1.3".into(),
        ProtocolVersion::TLSv1_2 => "TLSv1.2".into(),
        ProtocolVersion::TLSv1_1 => "TLSv1.1".into(),
        ProtocolVersion::TLSv1_0 => "TLSv1.0".into(),
        other => format!("{other:?}"),
    }
}

/// Collects negotiated parameters and the decoded leaf certificate.
pub(crate) fn security_info(connection: &ClientConnection) -> SecurityInfo {
    let certificates = connection.peer_certificates().unwrap_or(&[]);
    SecurityInfo {
        protocol: connection
            .protocol_version()
            .map(protocol_name)
            .unwrap_or_default(),
        cipher_suite: connection
            .negotiated_cipher_suite()
            .map(|suite| {
                let id = suite.suite();
                id.as_str()
                    .map(str::to_string)
                    .unwrap_or_else(|| format!("{id:?}"))
            })
            .unwrap_or_default(),
        key_exchange_group: connection
            .negotiated_key_exchange_group()
            .map(|group| format!("{:?}", group.name())),
        alpn: connection
            .alpn_protocol()
            .map(|p| String::from_utf8_lossy(p).into_owned()),
        resumed: connection.handshake_kind() == Some(HandshakeKind::Resumed),
        certificate: certificates
            .first()
            .and_then(|c| parse_certificate(c.as_ref())),
        certificate_chain_length: certificates.len(),
    }
}
