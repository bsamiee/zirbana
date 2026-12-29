use std::collections::BTreeSet;

use itertools::Itertools;
use reqwest::Method;
use serde::Deserialize;
use url::Host;
use zirbana_accounts::{Provider, ProviderError, Refusal, cloudflare::Client};

// --- [TYPES] ---------------------------------------------------------------------------

#[derive(Deserialize)]
struct Certificate {
    hosts: Vec<String>,
    status: String,
}

// --- [OPERATIONS] ----------------------------------------------------------------------

pub(crate) fn hostname(name: &str, provider: Provider) -> Result<String, ProviderError> {
    let (wildcard, domain) = name.strip_prefix("*.").map_or(("", name), |domain| ("*.", domain));
    match Host::parse(domain.strip_suffix('.').unwrap_or(domain)) {
        Ok(Host::Domain(domain)) if !domain.contains('*') => Ok(format!("{wildcard}{domain}")),
        _ => Err(provider.refuse(name, "a hostname is a domain name, with `*` as its first label alone")),
    }
}

pub async fn check_certificate(client: &Client, (zone, domain): (&str, &str), host: &str) -> Result<(), ProviderError> {
    let provider = Provider::Cloudflare;
    let (apex, name) = (hostname(domain, provider)?, hostname(host, provider)?);
    let parent = name.split_once('.').map(|(_, parent)| parent);
    if name == apex || parent == Some(apex.as_str()) {
        return Ok(());
    }
    let read = async |path: &[&str]| {
        let result = client.list::<Certificate>(|| client.request(Method::GET, path.iter().copied())).await;
        let certificates = result.map_err(ProviderError::unread(format_args!("the certificate of {host}, for which its token needs `SSL and Certificates Read`,")))?;
        let active = certificates.into_iter().filter(|certificate| certificate.status == "active");
        active.flat_map(|certificate| certificate.hosts).map(|host| hostname(&host, provider)).collect::<Result<BTreeSet<_>, _>>()
    };
    let covers = |hosts: &BTreeSet<String>| hosts.contains(&name) || parent.is_some_and(|suffix| hosts.contains(&format!("*.{suffix}")));
    let issued = read(&["zones", zone, "ssl", "certificate_packs"]).await?;
    if covers(&issued) {
        return Ok(());
    }
    let uploaded = read(&["zones", zone, "custom_certificates"]).await?;
    covers(&uploaded).ok_or_else(|| {
        let hosts = issued.union(&uploaded).join(", ");
        let names = if hosts.is_empty() { "nothing" } else { &hosts };
        provider.refuse(format_args!("{host} beside certificates for {names}"), Refusal::Unsupported("none of them covers it, and visitors get a TLS error"))
    })
}
