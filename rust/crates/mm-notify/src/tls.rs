// SPDX-License-Identifier: Apache-2.0
//! TLS for https deliveries, as strict as Python's `ssl.create_default_context()` with `minimum_version =
//! TLSv1_2`: TLS 1.2 or 1.3 only, the certificate chain verified against the system's trust store
//! (rustls-native-certs: SSL_CERT_FILE / SSL_CERT_DIR when set, else the platform's roots, as OpenSSL's default
//! paths), and the host name (or IP address) checked against the certificate. The roots are read at each call,
//! as Python makes its context at each call. Every socket read and write under rustls goes through
//! [`DeadlineSock`], so the handshake and the record reads are bounded by the delivery's one deadline.

use std::io;
use std::sync::Arc;
use std::time::Instant;

use rustls::pki_types::ServerName;
use rustls::{ClientConfig, ClientConnection, RootCertStore, StreamOwned};

use crate::http::{Conn, DeadlineSock, NetError, from_io, remaining};

impl Conn for StreamOwned<ClientConnection, DeadlineSock> {}

/// The client settings: ring, TLS 1.3 and 1.2, the trust store's roots, no client certificate.
fn client_config() -> Result<Arc<ClientConfig>, NetError> {
    let mut roots = RootCertStore::empty();
    let found = rustls_native_certs::load_native_certs();
    let _ = roots.add_parsable_certificates(found.certs);
    let provider = Arc::new(rustls::crypto::ring::default_provider());
    let cfg = ClientConfig::builder_with_provider(provider)
        .with_protocol_versions(&[&rustls::version::TLS13, &rustls::version::TLS12])
        .map_err(|_| NetError::Tls)?
        .with_root_certificates(roots)
        .with_no_client_auth();
    Ok(Arc::new(cfg))
}

/// A TLS failure as Python's ssl module would raise it: a certificate that is not trusted (or not for this host)
/// is SSLCertVerificationError, anything else SSLError; a timeout or socket error stays what it is.
fn classify(e: &io::Error) -> NetError {
    match e.get_ref().and_then(|x| x.downcast_ref::<rustls::Error>()) {
        Some(rustls::Error::InvalidCertificate(_)) => NetError::CertUntrusted,
        Some(_) => NetError::Tls,
        None => from_io(e),
    }
}

/// Wrap a connected socket in TLS for host (a DNS name or an IP literal) and finish the handshake before the
/// deadline.
pub(crate) fn wrap(
    sock: DeadlineSock,
    host: &str,
    deadline: Instant,
) -> Result<Box<dyn Conn>, NetError> {
    let name = ServerName::try_from(host.to_string()).map_err(|_| NetError::Tls)?;
    let conn = ClientConnection::new(client_config()?, name).map_err(|_| NetError::Tls)?;
    let mut stream = StreamOwned::new(conn, sock);
    while stream.conn.is_handshaking() {
        remaining(deadline)?; // and DeadlineSock bounds every socket read and write inside complete_io
        match stream.conn.complete_io(&mut stream.sock) {
            Ok((0, 0)) if stream.conn.is_handshaking() => return Err(NetError::Reset),
            Ok(_) => {}
            Err(e) if e.kind() == io::ErrorKind::Interrupted => {}
            Err(e) => return Err(classify(&e)),
        }
    }
    Ok(Box::new(stream))
}
