use core::future::ready;

use futures::{StreamExt, TryStreamExt, stream};
use reqwest::Method;
use serde::Deserialize;
use zirbana_accounts::{ProviderError, Refusal, cloudflare::Client};
use zirbana_certificates::SubjectName;

use crate::PROVIDER;
use crate::hostnames::domain;

// --- [TYPES] ---------------------------------------------------------------------------

#[derive(PartialEq, Eq, Deserialize)]
#[serde(rename_all = "snake_case")]
enum Status {
    Active,
    #[serde(other)]
    Inactive,
}

#[derive(Deserialize)]
struct Certificate {
    hosts: Vec<SubjectName>,
    status: Status,
}

// --- [OPERATIONS] ----------------------------------------------------------------------

pub async fn check_certificate(client: &Client, (zone, apex): (&str, &str), host: &str) -> Result<(), ProviderError> {
    let name = SubjectName::from(domain(host)?);
    let universal = [domain(apex)?, domain(&format!("*.{apex}"))?].map(|own| Ok::<_, ProviderError>(SubjectName::from(own)));
    let read = async |path: &[&str]| {
        let listed = client.list::<Certificate>(|| client.request(Method::GET, path.iter().copied())).await;
        let certificates = listed.map_err(ProviderError::unread(format_args!("the certificate of {host}, for which its token needs `SSL and Certificates Read`,")))?;
        let names = certificates.into_iter().filter(|certificate| certificate.status == Status::Active).flat_map(|certificate| certificate.hosts);
        Ok::<_, ProviderError>(stream::iter(names.map(Ok::<_, ProviderError>)))
    };
    let paths: [&[&str]; 2] = [&["zones", zone, "ssl", "certificate_packs"], &["zones", zone, "custom_certificates"]];
    let names = stream::iter(universal).chain(stream::iter(paths).then(read).try_flatten());
    let is_covered = names.try_any(|own| ready(own.covers(&name))).await?;
    is_covered.ok_or_else(|| PROVIDER.refuse(host, Refusal::Unsupported("no active certificate of its zone covers it, and visitors get a TLS error")))
}
