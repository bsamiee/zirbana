use core::{iter, time::Duration};
use std::collections::{BTreeMap, BTreeSet};

use itertools::Itertools;
use jiff::Timestamp;
use rustls_pki_types::DnsName;
use serde::Deserialize;
use sha2::{Digest, Sha256};
use tokio::time::Instant;

use super::configuration::{Router, Routes, Tls, host_rule, normalize_hostname};
use super::runtime::without_provider;
use super::startup::Startup;
use super::{Administration, Host, Proxy, RouteError, poll_until};

// --- [TYPES] ---------------------------------------------------------------------------

#[derive(Debug, Deserialize, PartialEq, Eq)]
#[serde(rename_all = "camelCase")]
pub struct CertificateMetadata {
    #[serde(rename = "name")]
    fingerprint: String,
    #[serde(default)]
    common_name: String,
    #[serde(default)]
    sans: Vec<String>,
    not_before: Timestamp,
    not_after: Timestamp,
}

impl CertificateMetadata {
    pub fn covering<'name>(certificates: &[Self], names: impl IntoIterator<Item = &'name str>, now: Timestamp) -> Option<BTreeMap<String, String>> {
        Self::selected(certificates, names)
            .map(|found| {
                let (name, certificate) = found?;
                (certificate.not_before..=certificate.not_after).contains(&now).then(|| (name.to_owned(), certificate.fingerprint.clone()))
            })
            .collect()
    }

    fn selected<'store, 'name>(certificates: &'store [Self], names: impl IntoIterator<Item = &'name str>) -> impl Iterator<Item = Option<(&'name str, &'store Self)>> {
        let store = certificates.iter().map(|certificate| (certificate.store_key(), certificate)).collect_vec();
        names.into_iter().map(move |name| {
            let dns = DnsName::try_from(normalize_hostname(name)).ok()?;
            let host: &str = dns.as_ref();
            let wildcard = iter::once("*").chain(host.split('.').skip(1)).join(".");
            let is_served = |key: &str| key.split(',').any(|domain| domain == host || domain.trim_end_matches('.') == wildcard);
            let (_, certificate) = store.iter().filter(|(key, _)| is_served(key)).max_set_by_key(|&(key, _)| key).into_iter().exactly_one().ok()?;
            certificate.matches(host).then_some((name, *certificate))
        })
    }

    fn store_key(&self) -> String {
        let common = (!self.common_name.is_empty()).then_some(&self.common_name);
        let alternative = self.sans.iter().filter(|name| **name != self.common_name);
        common.into_iter().chain(alternative).map(|name| name.to_ascii_lowercase()).sorted_unstable().join(",")
    }

    fn matches(&self, server: &str) -> bool {
        self.sans.iter().any(|san| match (san.split_once('.'), server.split_once('.')) {
            (Some(("*", suffix)), Some((_, parent))) => suffix.contains('.') && suffix.eq_ignore_ascii_case(parent),
            _ => san.eq_ignore_ascii_case(server),
        })
    }
}

// --- [OPERATIONS] ----------------------------------------------------------------------

impl<H: Host> Proxy<H> {
    // --- [OBSERVATION]

    pub async fn certificates(&self, names: &BTreeSet<String>) -> Result<Option<BTreeMap<String, String>>, H::Error> {
        let certificates = self.certificate_metadata().await?;
        Ok(CertificateMetadata::covering(&certificates, names.iter().map(String::as_str), Timestamp::now()))
    }

    pub async fn certificate_expirations(&self, names: &BTreeSet<String>) -> Result<BTreeMap<String, Timestamp>, H::Error> {
        let certificates = self.certificate_metadata().await?;
        let selected = CertificateMetadata::selected(&certificates, names.iter().map(String::as_str));
        Ok(selected.flatten().map(|(name, certificate)| (name.to_owned(), certificate.not_after)).collect())
    }

    async fn certificate_metadata(&self) -> Result<Vec<CertificateMetadata>, H::Error> { self.get_json(&format!("certificates?per_page={}", i32::MAX)).await }

    // --- [ORDERS]

    pub async fn account(&self) -> Result<Option<Vec<u8>>, H::Error> {
        let account = self.host.read(&self.account_path()).await?;
        Ok(account.filter(|account| !account.trim_ascii().is_empty()))
    }

    pub(super) fn account_path(&self) -> String { format!("{}/{}", self.directory, Startup::CERTIFICATES) }

    pub async fn certify(&self, resolver: &str, names: &BTreeSet<String>, within: Duration) -> Result<BTreeMap<String, String>, H::Error> {
        let covered = match self.certificates(names).await? {
            Some(covered) => Ok(covered),
            None => self.order(&order_file(names), resolver, names, within).await,
        };
        let removed = self.cancel_order(names).await;
        covered.and_then(|covered| removed.map(|()| covered))
    }

    pub async fn cancel_order(&self, names: &BTreeSet<String>) -> Result<(), H::Error> { self.host.write(&BTreeMap::from([(self.path(&order_file(names)), None)])).await }

    async fn order(&self, file: &str, resolver: &str, names: &BTreeSet<String>, within: Duration) -> Result<BTreeMap<String, String>, H::Error> {
        let started = Instant::now();
        let left = || within.saturating_sub(started.elapsed());
        let (shortest, longest) = (Duration::from_secs(20), Duration::from_mins(12));
        let order_routers = challenge_routers(&format!("{file}_{}", Timestamp::now().as_nanosecond()), names, |rule| Router {
            entry_points: BTreeSet::from([Administration::ENTRY_POINT.to_owned()]),
            rule,
            priority: 1,
            service: "noop@internal".to_owned(),
            tls: Some(Tls { cert_resolver: Some(resolver.to_owned()) }),
            ..Router::default()
        });
        let response_routers = challenge_routers(file, names, |rule| Router {
            rule: format!(r#"{rule} && PathPrefix("/.well-known/acme-challenge/")"#),
            priority: 1 << 32,
            service: "acme-http@internal".to_owned(),
            ..Router::default()
        });
        let order_names = order_routers.keys().cloned().collect::<BTreeSet<_>>();
        let responses = Routes { routers: response_routers, ..Routes::default() };
        let challenge = BTreeMap::from([(self.path(file), responses.contents(file)?)]);
        let order_configuration = Routes { routers: iter::chain(order_routers, responses.routers).collect(), ..Routes::default() };
        loop {
            let ordered = self.install([(file, &order_configuration)], left()).await;
            let answering = self.host.write(&challenge).await;
            ordered.and(answering)?;
            let next = (started.elapsed() * 4).clamp(shortest, longest);
            let wait = Some(next).filter(|next| *next + shortest <= left()).unwrap_or_else(left);
            match poll_until(wait, async || self.certificates(names).await, Option::is_some).await? {
                Some(covered) => return Ok(covered),
                None if left().is_zero() => {
                    let reasons = self.logged_errors("routerName", |router| order_names.contains(without_provider(router))).await;
                    return Err(RouteError::Uncertified { names: names.clone(), reasons }.into());
                }
                None => {}
            }
        }
    }
}

fn order_file(names: &BTreeSet<String>) -> String { format!("certificates-{}", hex::encode(Sha256::digest(names.iter().join(",").as_bytes()))) }

fn challenge_routers(id: &str, names: &BTreeSet<String>, router: impl Fn(String) -> Router) -> BTreeMap<String, Router> {
    names.iter().map(|host| (format!("{id}_{host}"), router(host_rule(&normalize_hostname(host))))).collect()
}
