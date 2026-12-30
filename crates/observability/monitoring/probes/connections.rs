use core::{net::SocketAddr, time::Duration};
use std::{error::Report, io, sync::Arc};

use futures::stream::{FuturesUnordered, StreamExt};
use itertools::Itertools;
use jiff::Timestamp;
use reqwest::{Client, ClientBuilder, Url, redirect::Policy};
use rustls_platform_verifier::Verifier;
use tokio::net::TcpStream;
use tokio::time::timeout;
use tokio_rustls::rustls::pki_types::CertificateDer;
use tokio_rustls::rustls::{self, ClientConfig, client::Resumption, crypto::aws_lc_rs};
use url::Host;
use x509_cert::{Certificate, der::Decode, time::Time};

use super::Validity;
use crate::InvalidSetting;

// --- [OPERATIONS] ----------------------------------------------------------------------

// --- [HTTP]

pub(crate) fn http_client(
    setting: &'static str,
    endpoint: &Url,
    certificates: &[CertificateDer<'static>],
    protocols: &[&[u8]],
    configure: impl FnOnce(ClientBuilder) -> ClientBuilder,
) -> Result<Client, InvalidSetting> {
    let client = Client::builder().user_agent(concat!(env!("CARGO_PKG_NAME"), "/", env!("CARGO_PKG_VERSION"))).redirect(Policy::none());
    let is_loopback = match endpoint.host() {
        Some(Host::Domain(domain)) => domain == "localhost",
        Some(Host::Ipv4(address)) => address.is_loopback(),
        Some(Host::Ipv6(address)) => address.is_loopback(),
        None => false,
    };
    let client = if is_loopback { client.no_proxy() } else { client };
    let client = match endpoint.scheme() {
        "http" => Ok(match tls_config(certificates, protocols) {
            Ok(config) => client.tls_backend_preconfigured(config),
            Err(_) => client.tls_certs_only([]),
        }),
        "https" => Ok(client.tls_backend_preconfigured(tls_config(certificates, protocols)?)),
        _ => Err(InvalidSetting::new(setting, "is no HTTP or HTTPS address")),
    }?;
    configure(client).build().map_err(|source| InvalidSetting::new(setting, Report::new(source).to_string()))
}

// --- [TLS]

pub(super) fn tls_config(certificates: &[CertificateDer<'static>], protocols: &[&[u8]]) -> Result<ClientConfig, InvalidSetting> {
    let invalid_certificate = |source: rustls::Error| InvalidSetting::new("certificates", source.to_string());
    let provider = Arc::new(aws_lc_rs::default_provider());
    let verifier = Verifier::new_with_extra_roots(certificates.iter().cloned(), Arc::clone(&provider)).map_err(invalid_certificate)?;
    let versions = ClientConfig::builder_with_provider(provider).with_safe_default_protocol_versions().map_err(invalid_certificate)?;
    let mut config = versions.dangerous().with_custom_certificate_verifier(Arc::new(verifier)).with_no_client_auth();
    config.resumption = Resumption::disabled();
    config.alpn_protocols = protocols.iter().map(|protocol| protocol.to_vec()).collect();
    Ok(config)
}

pub(super) fn validity(certificate: impl AsRef<[u8]>) -> Option<Validity> {
    let certificate = Certificate::from_der(certificate.as_ref()).ok()?;
    let instant = |time: Time| Timestamp::from_duration(time.to_unix_duration().try_into().ok()?).ok();
    let period = certificate.tbs_certificate().validity();
    Some(Validity { from: instant(period.not_before)?, until: instant(period.not_after)? })
}

// --- [TCP]

pub(super) async fn connect(addresses: &[SocketAddr]) -> io::Result<TcpStream> {
    const ATTEMPT_DELAY: Duration = Duration::from_millis(250);
    let (preferred, other) = addresses.iter().copied().partition::<Vec<_>, _>(|address| addresses.first().is_some_and(|first| first.is_ipv6() == address.is_ipv6()));
    let mut pending_addresses = preferred.into_iter().interleave(other);
    let (mut attempts, mut last_error) = (FuturesUnordered::new(), io::ErrorKind::AddrNotAvailable.into());
    loop {
        attempts.extend(pending_addresses.next().map(TcpStream::connect));
        match timeout(ATTEMPT_DELAY, attempts.next()).await {
            Ok(Some(Ok(stream))) => break Ok(stream),
            Ok(Some(Err(source))) => last_error = source,
            Ok(None) => break Err(last_error),
            Err(_) => {}
        }
    }
}
