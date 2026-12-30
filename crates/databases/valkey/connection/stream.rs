use core::pin::Pin;
use std::io::{self, ErrorKind};
use std::sync::Arc;

use rustls_platform_verifier::BuilderVerifierExt;
use tokio::io::{AsyncRead, AsyncWrite};
use tokio::net::TcpStream;
use tokio_rustls::TlsConnector;
use tokio_rustls::rustls::pki_types::{CertificateDer, ServerName, pem::PemObject};
use tokio_rustls::rustls::{ClientConfig, RootCertStore, crypto::aws_lc_rs};
use url::Host;

use super::{Endpoint, Tls};
use crate::ValkeyError;

// --- [TYPES] ---------------------------------------------------------------------------

pub(crate) trait ByteStream: AsyncRead + AsyncWrite + Send {}

impl<S: AsyncRead + AsyncWrite + Send> ByteStream for S {}

impl Tls {
    fn connector(&self) -> io::Result<Option<TlsConnector>> {
        let versions = || ClientConfig::builder_with_provider(Arc::new(aws_lc_rs::default_provider())).with_safe_default_protocol_versions().map_err(io::Error::other);
        let trusting = match self {
            Self::Disabled => return Ok(None),
            Self::Platform => versions()?.with_platform_verifier().map_err(io::Error::other)?,
            Self::Authority(bundle) => versions()?.with_root_certificates(authorities(bundle)?),
            Self::Unverified => return Err(io::Error::new(ErrorKind::InvalidData, "no authority is known that could verify the certificate of this server. State it as `Tls::Authority`")),
        };
        Ok(Some(TlsConnector::from(Arc::new(trusting.with_no_client_auth()))))
    }
}

impl Endpoint {
    pub(crate) async fn open(&self) -> Result<Pin<Box<dyn ByteStream>>, ValkeyError> { self.stream().await.map_err(|source| self.unreachable(source)) }

    pub(crate) fn unreachable(&self, source: io::Error) -> ValkeyError { ValkeyError::Connection { host: self.host.clone(), port: self.port, source } }

    async fn stream(&self) -> io::Result<Pin<Box<dyn ByteStream>>> {
        let host = match &self.host {
            Host::Domain(name) => name.clone(),
            Host::Ipv4(address) => address.to_string(),
            Host::Ipv6(address) => address.to_string(),
        };
        let connector = self.tls.connector()?;
        let socket = TcpStream::connect((host.as_str(), self.port.get())).await?;
        socket.set_nodelay(true)?;
        match connector {
            None => Ok(Box::pin(socket)),
            Some(connector) => Ok(Box::pin(connector.connect(ServerName::try_from(host).map_err(io::Error::other)?, socket).await?)),
        }
    }
}

// --- [OPERATIONS] ----------------------------------------------------------------------

fn authorities(bundle: &str) -> io::Result<RootCertStore> {
    let mut roots = RootCertStore::empty();
    CertificateDer::pem_slice_iter(bundle.as_bytes()).try_for_each(|certificate| roots.add(certificate.map_err(io::Error::other)?).map_err(io::Error::other))?;
    (!roots.is_empty()).then_some(roots).ok_or_else(|| io::Error::new(ErrorKind::InvalidData, "the certificate authority holds no certificate in PEM"))
}
