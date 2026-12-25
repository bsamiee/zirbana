use core::iter;
use core::time::Duration;
use std::collections::{BTreeMap, BTreeSet};

use backon::{ConstantBuilder, Retryable};
use itertools::Itertools;
use jiff::Timestamp;
use rustls_pki_types::DnsName;
use serde::Deserialize;
use tokio::time::Instant;

use super::configuration::{Router, Tls, literal};
use super::proxy::{Host, Proxy, decode};
use super::{Administration, FILE_PROVIDER, Routes, host_name};
use crate::routes::RouteError;

// --- [VALUES] --------------------------------------------------------------------------

const SHORTEST_WAIT: Duration = Duration::from_secs(20);

const LONGEST_WAIT: Duration = Duration::from_mins(12);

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

enum Pending<E> {
    Uncovered { rest: Duration },
    Failed(E),
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct LogEntry {
    level: String,
    router_name: String,
    error: Option<String>,
    message: String,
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
        match self.certificates(names).await? {
            Some(covered) => Ok(covered),
            None => self.order(resolver, names, within).await,
        }
    }

    async fn order(&self, resolver: &str, names: &BTreeSet<String>, within: Duration) -> Result<BTreeMap<String, String>, H::Error> {
        let started = Instant::now();
        let left = || within.saturating_sub(started.elapsed());
        let file = format!("certificates-{}", hex::encode(hmac_sha256::Hash::hash(names.iter().join(",").as_bytes())));
        let orders = orders(&format!("{file}_{}", Timestamp::now().as_nanosecond()), resolver, names);
        let attempt = async || -> Result<BTreeMap<String, String>, Pending<H::Error>> {
            let loaded = self.install(&file, &orders, left()).await;
            let withdrawn = self.install(&file, &Routes::default(), left()).await;
            loaded.and(withdrawn).map_err(Pending::Failed)?;
            let wait = (started.elapsed() * 4).clamp(SHORTEST_WAIT, LONGEST_WAIT).min(left());
            let rest = left().saturating_sub(wait);
            let covered = self.until(wait, async || self.certificates(names).await, |covered| Ok(covered.ok_or(()))).await;
            covered.map_err(Pending::Failed)?.map_err(|()| Pending::Uncovered { rest })
        };
        let rounds = ConstantBuilder::default().with_delay(Duration::ZERO).without_max_times();
        match attempt.retry(rounds).when(|pending| matches!(pending, Pending::Uncovered { rest } if !rest.is_zero())).await {
            Ok(covered) => Ok(covered),
            Err(Pending::Failed(error)) => Err(error),
            Err(Pending::Uncovered { .. }) => {
                let reasons = self.host.log().await.map_or_default(|log| refusals(&log, &orders));
                Err(RouteError::Uncertified { names: names.clone(), reasons }.into())
            }
        }
    }
}

fn orders(id: &str, resolver: &str, names: &BTreeSet<String>) -> Routes {
    let router = |host: &String| Router {
        entry_points: BTreeSet::from([Administration::ENTRY_POINT.to_owned()]),
        rule: format!("Host({})", literal(host_name(host).as_bytes())),
        priority: 1,
        service: "noop@internal".to_owned(),
        tls: Some(Tls { cert_resolver: Some(resolver.to_owned()) }),
        ..Router::default()
    };
    Routes { routers: names.iter().map(|host| (format!("{id}_{host}"), router(host))).collect(), ..Routes::default() }
}

fn refusals(log: &[u8], orders: &Routes) -> Vec<String> {
    let entries = log.split(|byte| *byte == b'\n').filter_map(|line| decode::<LogEntry>(line).ok()).filter(|entry| entry.level == "error");
    let ours = entries.filter(|entry| entry.router_name.strip_suffix(FILE_PROVIDER).is_some_and(|id| orders.routers.contains_key(id)));
    let latest = ours.map(|LogEntry { router_name, error, message, .. }| (router_name, error.unwrap_or(message))).collect::<BTreeMap<_, _>>();
    latest.into_values().collect()
}
