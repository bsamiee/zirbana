use core::iter;
use core::time::Duration;
use std::collections::{BTreeMap, BTreeSet};

use itertools::Itertools;
use jiff::Timestamp;
use rustls_pki_types::DnsName;
use serde::Deserialize;
use sha2::{Digest, Sha256};
use tokio::time::Instant;

use super::configuration::{Router, Tls, host_name, host_rule};
use super::proxy::{Host, Proxy, until};
use super::runtime::{local, marked};
use super::{Administration, RouteError, Routes};

// --- [TYPES] ---------------------------------------------------------------------------

#[derive(Debug, Deserialize, PartialEq, Eq)]
#[serde(rename_all = "camelCase")]
pub struct Certificate {
    name: String,
    #[serde(default)]
    common_name: String,
    #[serde(default)]
    sans: Vec<String>,
    not_before: Timestamp,
    not_after: Timestamp,
}

// --- [OPERATIONS] ----------------------------------------------------------------------

// --- [SELECTION]

impl Certificate {
    pub fn cover<'name>(certificates: Vec<Self>, names: impl IntoIterator<Item = &'name str>, now: Timestamp) -> Option<BTreeMap<String, String>> {
        let store = certificates.into_iter().map(|certificate| (certificate.store_key(), certificate)).collect_vec();
        let covering = |name: &'name str| {
            let host = DnsName::try_from(host_name(name)).ok()?;
            let server: &str = host.as_ref();
            let wildcard = iter::once("*").chain(server.split('.').skip(1)).join(".");
            let is_served = |key: &str| key.split(',').any(|domain| domain == server || domain.trim_end_matches('.') == wildcard);
            let ranked = store.iter().filter(|(key, _)| is_served(key)).max_set_by_key(|&(key, _)| key);
            let (_, certificate) = ranked.into_iter().exactly_one().ok()?;
            certificate.is_accepted(server, now).then(|| (name.to_owned(), certificate.name.clone()))
        };
        names.into_iter().map(covering).collect()
    }

    fn store_key(&self) -> String {
        let common = (!self.common_name.is_empty()).then_some(&self.common_name);
        let alternative = self.sans.iter().filter(|name| **name != self.common_name);
        common.into_iter().chain(alternative).map(|name| name.to_ascii_lowercase()).sorted_unstable().join(",")
    }

    fn is_accepted(&self, server: &str, now: Timestamp) -> bool {
        let is_named = |san: &String| match (san.split_once('.'), server.split_once('.')) {
            (Some(("*", suffix)), Some((_, parent))) => suffix.contains('.') && suffix.eq_ignore_ascii_case(parent),
            _ => san.eq_ignore_ascii_case(server),
        };
        (self.not_before..=self.not_after).contains(&now) && self.sans.iter().any(is_named)
    }
}

// --- [ISSUANCE]

impl<H: Host> Proxy<H> {
    pub async fn certificates(&self, names: &BTreeSet<String>) -> Result<Option<BTreeMap<String, String>>, H::Error> {
        let held = self.ask(&format!("certificates?per_page={}", i32::MAX)).await?;
        Ok(Certificate::cover(held, names.iter().map(String::as_str), Timestamp::now()))
    }

    pub async fn certify(&self, resolver: &str, names: &BTreeSet<String>, within: Duration) -> Result<BTreeMap<String, String>, H::Error> {
        let file = format!("certificates-{}", hex::encode(Sha256::digest(names.iter().join(",").as_bytes())));
        let covered = match self.certificates(names).await? {
            Some(covered) => Ok(covered),
            None => self.order(&file, resolver, names, within).await,
        };
        let withdrawn = self.host.write(&self.path(&file), None).await;
        covered.and_then(|covered| withdrawn.map(|()| covered))
    }

    async fn order(&self, file: &str, resolver: &str, names: &BTreeSet<String>, within: Duration) -> Result<BTreeMap<String, String>, H::Error> {
        let started = Instant::now();
        let left = || within.saturating_sub(started.elapsed());
        let (shortest, longest) = (Duration::from_secs(20), Duration::from_mins(12));
        let orders = routers(&format!("{file}_{}", Timestamp::now().as_nanosecond()), names, |rule| Router {
            entry_points: BTreeSet::from([Administration::ENTRY_POINT.to_owned()]),
            rule,
            priority: 1,
            service: "noop@internal".to_owned(),
            tls: Some(Tls { cert_resolver: Some(resolver.to_owned()) }),
            ..Router::default()
        });
        let answers = routers(file, names, |rule| Router {
            rule: format!(r#"{rule} && PathPrefix("/.well-known/acme-challenge/")"#),
            priority: 1 << 32,
            service: "acme-http@internal".to_owned(),
            ..Router::default()
        });
        let both = Routes { routers: iter::chain(orders.clone(), answers.clone()).collect(), ..Routes::default() };
        let answering = marked(file, &Routes { routers: answers, ..Routes::default() })?;
        loop {
            let placed = self.install(file, &both, left()).await;
            let ordered = self.host.write(&self.path(file), answering.as_deref()).await;
            placed.and(ordered)?;
            let next = (started.elapsed() * 4).clamp(shortest, longest);
            let wait = Some(next).filter(|next| *next + shortest <= left()).unwrap_or_else(left);
            match until(wait, async || self.certificates(names).await, Option::is_some).await? {
                Some(covered) => return Ok(covered),
                None if left().is_zero() => {
                    let reasons = self.logged_errors("routerName", |router| orders.contains_key(local(router))).await;
                    return Err(RouteError::Uncertified { names: names.clone(), reasons }.into());
                }
                None => {}
            }
        }
    }
}

fn routers(id: &str, names: &BTreeSet<String>, router: impl Fn(String) -> Router) -> BTreeMap<String, Router> { names.iter().map(|host| (format!("{id}_{host}"), router(host_rule(host)))).collect() }
