use core::{fmt, future::ready, hash::BuildHasher, net::IpAddr};
use std::collections::{BTreeMap, BTreeSet};
use std::hash::RandomState;

use futures::{StreamExt, stream};
use hickory_resolver::TokioResolver;
use hickory_resolver::proto::rr::rdata::CNAME;
use hickory_resolver::proto::rr::{Name, RData, RecordType};
use itertools::Itertools;
use serde::Serialize;

use crate::delegation::Delegation;
use crate::errors::DnsError;
use crate::name_servers::{Answer, Answers, NameServers, Servers, addresses};
use crate::records::{RecordKey, RecordSet};
use crate::zones::ZoneClient;

// --- [TYPES] ---------------------------------------------------------------------------

#[derive(Debug, Clone, PartialEq, Eq, PartialOrd, Ord, Serialize, derive_more::Display)]
pub enum Expectation {
    #[display("published")]
    Published(RecordSet),
    #[display("included")]
    Included(RecordSet),
    #[display("withdrawn")]
    Withdrawn(RecordSet),
    #[display("absent")]
    Absent(RecordKey),
}

impl Expectation {
    pub const fn records(&self) -> Option<&RecordSet> {
        match self {
            Self::Published(records) | Self::Included(records) | Self::Withdrawn(records) => Some(records),
            Self::Absent(_) => None,
        }
    }

    pub const fn key(&self) -> &RecordKey {
        match self {
            Self::Published(records) | Self::Included(records) | Self::Withdrawn(records) => records.key(),
            Self::Absent(key) => key,
        }
    }

    pub fn holds(&self, answer: &Answer) -> bool {
        match (self, answer) {
            (Self::Published(records), Answer::Served { values, .. }) if records.is_proxied() => values.iter().all(|value| value.ip_addr().is_some()) && values.is_disjoint(records.values()),
            (Self::Published(records), Answer::Served { ttl, values }) =>
                values == records.values() && (records.key().kind == RecordType::NS || records.ttl().seconds().is_none_or(|seconds| seconds == *ttl)),
            (Self::Included(records), Answer::Served { values, .. }) => records.values().is_subset(values),
            (Self::Withdrawn(records), Answer::Served { values, .. }) => !records.is_proxied() && values.is_disjoint(records.values()),
            (Self::Withdrawn(_) | Self::Absent(_), Answer::Absent | Answer::Delegated(_)) => true,
            (Self::Absent(_), Answer::Served { .. }) | (_, Answer::Absent | Answer::Delegated(_) | Answer::Unusable(_)) => false,
        }
    }

    const fn is_withdrawal(&self) -> bool { matches!(self, Self::Withdrawn(_) | Self::Absent(_)) }
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct Propagation {
    pub expected: Expectation,
    pub answers: Answers,
}

impl Propagation {
    pub fn is_proven(&self) -> bool { self.objections().is_empty() }

    fn objections(&self) -> Vec<String> {
        let Self { expected, answers: Answers(answers) } = self;
        let unserved = (answers.is_empty() && !expected.is_withdrawal()).then(|| "no name server is named for the zone".to_owned());
        let objections = answers.iter().flat_map(|(server, answers)| match answers {
            Err(reason) => vec![reason.clone()],
            Ok(answers) => answers.iter().filter(|(_, answer)| !expected.holds(answer)).map(|(ip, answer)| format!("{server} at {ip} answers {answer}")).collect(),
        });
        unserved.into_iter().chain(objections).collect()
    }
}

impl fmt::Display for Propagation {
    fn fmt(&self, line: &mut fmt::Formatter<'_>) -> fmt::Result {
        let Self { expected, .. } = self;
        write!(line, "{}", expected.key())?;
        expected.records().iter().try_for_each(|records| write!(line, " {records}"))?;
        match self.objections().as_slice() {
            [] => write!(line, " is {expected}"),
            reasons => write!(line, " is not {expected} yet: {}", reasons.iter().format("; ")),
        }
    }
}

// --- [OPERATIONS] ----------------------------------------------------------------------

impl ZoneClient {
    pub fn with_resolver(self, resolver: TokioResolver) -> Self { Self { resolver, ..self } }
    pub fn listed(self) -> Self { Self { servers: Servers::Listed, ..self } }

    pub async fn propagation(&self, expected: Vec<Expectation>) -> Result<Vec<Propagation>, DnsError> {
        let (zone, resolver) = (&self.zone.observed, &self.resolver);
        zone.require_public()?;
        expected.iter().try_for_each(|each| zone.check_record_name(each.key()))?;
        let apex = zone.apex()?;
        let servers = match self.servers {
            Servers::Delegated => Delegation::of(resolver, apex.clone()).await?.serving()?,
            Servers::Listed => {
                let listed = Some(zone.servers()?).filter(|servers| !servers.is_empty()).ok_or_else(|| DnsError::refused(&zone.domain, "its provider lists no name servers for it"))?;
                NameServers::locate(resolver, listed, &BTreeMap::new()).await
            }
        };
        let share = resolver.options().max_active_requests.div_ceil(servers.0.len().max(1));
        let answers = servers.ask(resolver, |ip| self.answers(ip, &apex, &expected, share)).await;
        Ok(expected.into_iter().enumerate().map(|(position, expected)| Propagation { expected, answers: Answers(servers.answers(|ip| answers.get(ip)?.get(position).cloned())) }).collect())
    }

    pub(crate) async fn prove(&self, expected: Vec<Expectation>) -> Result<(), DnsError> {
        let unproven = self.propagation(expected).await?.into_iter().filter(|proof| !proof.is_proven()).collect_vec();
        unproven.is_empty().ok_or_else(|| self.unconfirmed(unproven, None))
    }

    async fn answers(&self, ip: IpAddr, apex: &Name, expected: &[Expectation], concurrent: usize) -> Vec<Result<Answer, String>> {
        let [first, rest @ ..] = expected else { return Vec::new() };
        match self.answer(ip, apex, first).await {
            silence @ Err(_) => vec![silence; expected.len()],
            answer => stream::once(ready(answer)).chain(stream::iter(rest).map(|other| self.answer(ip, apex, other)).buffered(concurrent)).collect().await,
        }
    }

    async fn answer(&self, ip: IpAddr, apex: &Name, expected: &Expectation) -> Result<Answer, String> {
        let (RecordKey { name, kind }, records) = (expected.key(), expected.records());
        let is_proxied = records.is_some_and(RecordSet::is_proxied);
        let alias = records.filter(|_| !is_proxied && *kind == RecordType::CNAME && self.capabilities().flattens_cnames);
        let (kind, other) = if is_proxied || alias.is_some() { (RecordType::A, Some(RecordType::AAAA)) } else { (*kind, None) };
        let ask = async |name: &Name| match (Answer::ask(&self.resolver, ip, apex, name, kind).await?, other) {
            (Answer::Absent | Answer::Delegated(_), Some(other)) => Answer::ask(&self.resolver, ip, apex, name, other).await,
            (answer, _) => Ok(answer),
        };
        let answer = ask(name).await?;
        let closest = if name.is_wildcard() { name.base_name() } else { name.clone() };
        let is_doubtful = expected.is_withdrawal() && matches!(answer, Answer::Served { .. }) && closest != *apex;
        let unused = format!("{:x}", RandomState::new().hash_one(name));
        Ok(match (closest.base_name().prepend_label(unused.as_str()), alias.and_then(|records| records.values().first()), answer) {
            (Ok(beside), _, answer) if is_doubtful && ask(&beside).await.as_ref() == Ok(&answer) => Answer::Absent,
            (_, Some(RData::CNAME(CNAME(target))), Answer::Served { ttl, values }) if values.iter().all(|value| value.ip_addr().is_some()) => match addresses(&self.resolver, target).await {
                Ok(own) if values.iter().filter_map(RData::ip_addr).all(|ip| own.contains(&ip)) =>
                    Answer::Served { ttl: alias.and_then(|records| records.ttl().seconds()).unwrap_or(ttl), values: BTreeSet::from([RData::CNAME(CNAME(target.clone()))]) },
                Ok(own) => Answer::Unusable(format!("{}, and its target {target} has {own:?}", values.iter().filter_map(RData::ip_addr).format(", "))),
                Err(reason) => Answer::Unusable(format!("an address, and those of its target {target} are unknown ({reason})")),
            },
            (_, _, answer) => answer,
        })
    }
}
