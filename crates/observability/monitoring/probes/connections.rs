use core::net::IpAddr;
use std::{error::Report, sync::Arc};

use jiff::Timestamp;
use reqwest::{Client, ClientBuilder, Url, redirect::Policy};
use rustls_platform_verifier::Verifier;
use tokio_rustls::rustls::pki_types::CertificateDer;
use tokio_rustls::rustls::{self, ClientConfig, client::Resumption, crypto::aws_lc_rs};
use x509_cert::{Certificate, der::Decode, time::Time};

use super::Validity;
use crate::InvalidSetting;

// --- [OPERATIONS] ----------------------------------------------------------------------

pub(crate) fn http_client(
    setting: &'static str,
    endpoint: &Url,
    certificates: &[CertificateDer<'static>],
    protocols: &[&[u8]],
    configure: impl FnOnce(ClientBuilder) -> ClientBuilder,
) -> Result<Client, InvalidSetting> {
    let client = Client::builder().user_agent(concat!(env!("CARGO_PKG_NAME"), "/", env!("CARGO_PKG_VERSION"))).redirect(Policy::none());
    let host = endpoint.host_str().unwrap_or_default().trim_matches(['[', ']']);
    let is_loopback = host == "localhost" || host.parse::<IpAddr>().is_ok_and(|address| address.is_loopback());
    let client = if is_loopback { client.no_proxy() } else { client };
    let client = match (endpoint.scheme(), tls_config(certificates, protocols)) {
        ("http", Err(_)) => client.tls_certs_only([]),
        ("http" | "https", config) => client.tls_backend_preconfigured(config?),
        _ => return Err(InvalidSetting::new(setting, "is no HTTP or HTTPS address")),
    };
    configure(client).build().map_err(|source| InvalidSetting::new(setting, Report::new(source).to_string()))
}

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
