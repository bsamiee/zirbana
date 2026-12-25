use std::collections::BTreeSet;

use itertools::Itertools;
use reqwest::Method;
use serde::Deserialize;
use url::Host;
use zirbana_accounts::cloudflare::Client;
use zirbana_accounts::{Provider, ProviderError, Refusal};

// --- [TYPES] ---------------------------------------------------------------------------

#[derive(Deserialize)]
struct Pack {
    hosts: BTreeSet<String>,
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
    let parent = name.split_once('.').map(|(_, parent)| parent);
    if name == apex || parent == Some(apex.as_str()) {
        return Ok(());
    }
    let packs = client.list::<Pack>(|| client.request(Method::GET, ["zones", zone, "ssl", "certificate_packs"])).await;
    let packs = packs.map_err(ProviderError::unread(format_args!("the certificate of {host}, for which its token needs `SSL and Certificates Read`,")))?;
    let held = packs.into_iter().flat_map(|pack| pack.hosts).collect::<BTreeSet<_>>();
    let is_covered = held.contains(&name) || held.iter().any(|held| held.strip_prefix("*.").is_some_and(|below| parent == Some(below)));
    let covered = || if held.is_empty() { "nothing".to_owned() } else { held.iter().join(", ") };
    is_covered.ok_or_else(|| Provider::Cloudflare.refuse(format_args!("{host} beside certificates for {}", covered()), Refusal::Unsupported("none of them covers it, and visitors get a TLS error")))
}
