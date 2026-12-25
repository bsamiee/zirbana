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
use super::proxy::{Host, LogEntry, Proxy, decode, until};
use super::runtime::marked;
use super::{Administration, FILE_PROVIDER, INTERNAL, Routes};
use crate::routes::RouteError;

// --- [VALUES] --------------------------------------------------------------------------

const SHORTEST_WAIT: Duration = Duration::from_secs(20);

const LONGEST_WAIT: Duration = Duration::from_mins(12);

const FOREMOST: usize = 1 << 32;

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
            let server = DnsName::try_from(host_name(name)).ok()?;
            let ranked = store.iter().filter(|(key, _)| is_served(key, server.as_ref())).max_set_by_key(|&(key, _)| key);
            let (_, certificate) = ranked.into_iter().exactly_one().ok()?;
            certificate.is_accepted(server.as_ref(), now).then(|| (name.to_owned(), certificate.name.clone()))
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

fn is_served(store_key: &str, server: &str) -> bool {
    let wildcard = iter::once("*").chain(server.split('.').skip(1)).join(".");
    store_key.split(',').any(|domain| domain == server || domain.trim_end_matches('.') == wildcard)
}

// --- [ISSUANCE]

impl<H: Host> Proxy<H> {
    pub async fn certificates(&self, names: &BTreeSet<String>) -> Result<Option<BTreeMap<String, String>>, H::Error> {
        let answer = self.host.get(&self.administration.certificates_url()).await?;
        Ok(Certificate::cover(decode(&answer)?, names.iter().map(String::as_str), Timestamp::now()))
    }

    pub async fn certify(&self, resolver: &str, names: &BTreeSet<String>, within: Duration) -> Result<BTreeMap<String, String>, H::Error> {
        let file = format!("certificates-{}", hex::encode(Sha256::digest(names.iter().join(",").as_bytes())));
        match self.certificates(names).await? {
            Some(covered) => self.host.write(&self.path(&file), None).await.map(|()| covered),
            None => {
                let ordered = self.order(&file, resolver, names, within).await;
                let withdrawn = self.host.write(&self.path(&file), None).await;
                ordered.and_then(|covered| withdrawn.map(|()| covered))
            }
        }
    }

    async fn order(&self, file: &str, resolver: &str, names: &BTreeSet<String>, within: Duration) -> Result<BTreeMap<String, String>, H::Error> {
        let started = Instant::now();
        let left = || within.saturating_sub(started.elapsed());
        let (orders, answers) = (orders(&format!("{file}_{}", Timestamp::now().as_nanosecond()), resolver, names), answers(file, names));
        let both = Routes { routers: orders.routers.clone().into_iter().chain(answers.routers.clone()).collect(), ..Routes::default() };
        let answering = marked(file, &answers)?;
        loop {
            let placed = self.install(file, &both, left()).await;
            let ordered = self.host.write(&self.path(file), answering.as_deref()).await;
            placed.and(ordered)?;
            let next = (started.elapsed() * 4).clamp(SHORTEST_WAIT, LONGEST_WAIT);
            let wait = Some(next).filter(|next| *next + SHORTEST_WAIT <= left()).unwrap_or_else(left);
            if let Some(covered) = until(wait, async || self.certificates(names).await, Option::is_some).await? {
                return Ok(covered);
            }
            if left().is_zero() {
                break;
            }
        }
        let is_ours = |entry: &LogEntry| entry.router_name.strip_suffix(FILE_PROVIDER).is_some_and(|id| orders.routers.contains_key(id));
        let ours = self.logged_errors().await.into_iter().filter(is_ours);
        let latest = ours.map(|entry| (entry.router_name.clone(), entry.reason())).collect::<BTreeMap<_, _>>();
        Err(RouteError::Uncertified { names: names.clone(), reasons: latest.into_values().collect() }.into())
    }
}

fn orders(id: &str, resolver: &str, names: &BTreeSet<String>) -> Routes {
    let router = |host: &String| Router {
        entry_points: BTreeSet::from([Administration::ENTRY_POINT.to_owned()]),
        rule: host_rule(host),
        priority: 1,
        service: format!("noop{INTERNAL}"),
        tls: Some(Tls { cert_resolver: Some(resolver.to_owned()) }),
        ..Router::default()
    };
    Routes { routers: names.iter().map(|host| (format!("{id}_{host}"), router(host))).collect(), ..Routes::default() }
}

fn answers(id: &str, names: &BTreeSet<String>) -> Routes {
    let router = |host: &String| Router {
        rule: format!(r#"{} && PathPrefix("/.well-known/acme-challenge/")"#, host_rule(host)),
        priority: FOREMOST,
        service: format!("acme-http{INTERNAL}"),
        ..Router::default()
    };
    Routes { routers: names.iter().map(|host| (format!("{id}_{host}"), router(host))).collect(), ..Routes::default() }
}
