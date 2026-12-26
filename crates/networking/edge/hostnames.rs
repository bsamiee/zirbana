use std::collections::BTreeSet;

use itertools::Itertools;
use reqwest::Method;
use serde::Deserialize;
use url::Host;
use zirbana_accounts::{Provider, ProviderError, Refusal, cloudflare::Client};

// --- [TYPES] ---------------------------------------------------------------------------

#[derive(Deserialize)]
struct CertificatePack {
    hosts: Vec<String>,
}

// --- [OPERATIONS] ----------------------------------------------------------------------

pub(crate) fn hostname(name: &str) -> Result<String, ProviderError> {
    let (wildcard, domain) = name.strip_prefix("*.").map_or(("", name), |domain| ("*.", domain));
    match Host::parse(domain.strip_suffix('.').unwrap_or(domain)) {
        Ok(Host::Domain(domain)) if !domain.contains('*') => Ok(format!("{wildcard}{domain}")),
        _ => Err(Provider::Cloudflare.refuse(name, "a hostname is a domain name, with `*` as its first label alone")),
    }
}

pub async fn check_certificate(client: &Client, (zone, domain): (&str, &str), host: &str) -> Result<(), ProviderError> {
    let (apex, name) = (hostname(domain)?, hostname(host)?);
    match name.split_once('.').map(|(_, parent)| parent) {
        parent if name == apex || parent == Some(apex.as_str()) => Ok(()),
        parent => {
            let packs = client.list::<CertificatePack>(|| client.request(Method::GET, ["zones", zone, "ssl", "certificate_packs"])).await;
            let packs = packs.map_err(ProviderError::unread(format_args!("the certificate of {host}, for which its token needs `SSL and Certificates Read`,")))?;
            let hosts = packs.into_iter().flat_map(|pack| pack.hosts).collect::<BTreeSet<_>>();
            let is_covered = hosts.contains(&name) || parent.is_some_and(|suffix| hosts.contains(&format!("*.{suffix}")));
            is_covered.ok_or_else(|| {
                let names = if hosts.is_empty() { "nothing".to_owned() } else { hosts.iter().join(", ") };
                Provider::Cloudflare.refuse(format_args!("{host} beside certificates for {names}"), Refusal::Unsupported("none of them covers it, and visitors get a TLS error"))
            })
        }
    }
}
