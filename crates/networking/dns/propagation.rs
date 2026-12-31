use core::net::{IpAddr, SocketAddr};
use core::{fmt, future::ready, hash::BuildHasher};
use std::{collections::BTreeMap, hash::RandomState};

use futures::{StreamExt, stream};
use hickory_resolver::TokioResolver;
use hickory_resolver::proto::op::Query;
use hickory_resolver::proto::rr::rdata::CNAME;
use hickory_resolver::proto::rr::{Name, RData, RecordType};
use itertools::Itertools;
use serde::Serialize;

use crate::delegation::Referrals;
use crate::errors::DnsError;
use crate::name_servers::{Absence, Answer, Answers, NameServers, Servers, addresses, exchange};
use crate::records::{RecordKey, RecordSet};
use crate::zones::{Visibility, ZoneClient};

// --- [TYPES] ---------------------------------------------------------------------------

// --- [EXPECTATIONS]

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
            (Self::Published(records), Answer::Served { ttl, .. }) => answer.serves(records) && (records.key().kind == RecordType::NS || records.ttl().seconds().is_none_or(|seconds| seconds == *ttl)),
            (Self::Included(records), Answer::Served { values, .. }) => records.values().is_subset(values),
            (Self::Published(records) | Self::Included(records), Answer::Flattened { .. }) => answer.serves(records),
            (Self::Withdrawn(records), Answer::Served { values, .. }) => !records.is_proxied() && values.is_disjoint(records.values()),
            (Self::Withdrawn(_) | Self::Absent(_), Answer::Absent(_)) => true,
            (Self::Absent(_), Answer::Served { .. }) | (_, Answer::Flattened { .. } | Answer::Absent(_) | Answer::Unusable(_) | Answer::Silent(_)) => false,
        }
    }

    const fn is_withdrawal(&self) -> bool { matches!(self, Self::Withdrawn(_) | Self::Absent(_)) }
}

// --- [PROOFS]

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
            Ok(answers) if answers.is_empty() => vec![format!("{server} has no address")],
            Ok(answers) => {
                let is_heard = |answer: &Answer| !matches!(answer, Answer::Silent(_));
                let is_reached = answers.values().any(is_heard);
                let contradicting = answers.iter().filter(|(_, answer)| is_heard(answer) == is_reached && !expected.holds(answer));
                contradicting.map(|(ip, answer)| format!("{server} at {ip} answers {answer}")).collect()
            }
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
            Servers::Delegated => Referrals::read(resolver, &apex).await?.servers(resolver).await?,
            Servers::Listed => {
                let listed = Some(zone.servers()?).filter(|servers| !servers.is_empty()).ok_or_else(|| DnsError::refused(&zone.domain, "its provider lists no name servers for it"))?;
                NameServers::locate(resolver, listed, &BTreeMap::new()).await
            }
        };
        let share = resolver.options().max_active_requests.div_ceil(servers.0.len().max(1));
        let answers = servers.ask(resolver, |ip| self.answers(ip, &apex, &expected, share)).await;
        Ok(expected.into_iter().enumerate().map(|(position, expected)| Propagation { expected, answers: servers.answers(|ip| answers.get(ip)?.get(position).cloned()) }).collect())
    }

    pub(crate) async fn unproven(&self, expected: Vec<Expectation>) -> Result<Vec<Propagation>, DnsError> {
        Ok(self.propagation(expected).await?.into_iter().filter(|proof| !proof.is_proven()).collect())
    }

    pub async fn private_resolution(&self, server: SocketAddr, records: &RecordSet) -> Result<Answer, DnsError> {
        let (zone, key) = (&self.zone.observed, records.key());
        zone.check_record_name(key)?;
        (zone.visibility == Some(Visibility::Private)).ok_or_else(|| DnsError::refused(&zone.domain, "a private resolver answers for a private zone"))?;
        let query = Query::query(key.name.clone(), key.kind);
        let reply = exchange(&self.resolver, server, query.clone(), true).await.map_err(DnsError::protocol(format_args!("ask {server} for {key}")))?;
        Ok(Answer::of(&query, &reply))
    }

    // --- [QUESTIONS]

    async fn answers(&self, ip: IpAddr, apex: &Name, expected: &[Expectation], concurrent: usize) -> Vec<Answer> {
        let [first, rest @ ..] = expected else { return Vec::new() };
        match self.answer(ip, apex, first).await {
            silent @ Answer::Silent(_) => vec![silent; expected.len()],
            answer => stream::once(ready(answer)).chain(stream::iter(rest).map(|other| self.answer(ip, apex, other)).buffered(concurrent)).collect().await,
        }
    }

    async fn answer(&self, ip: IpAddr, apex: &Name, expected: &Expectation) -> Answer {
        let name = &expected.key().name;
        let answer = self.answer_for_name(ip, apex, name, expected).await;
        let closest = if name.is_wildcard() { name.base_name() } else { name.clone() };
        let is_doubtful = expected.is_withdrawal() && matches!(answer, Answer::Served { .. } | Answer::Flattened { .. }) && !expected.holds(&answer) && closest != *apex;
        let unused = format!("{:x}", RandomState::new().hash_one(name));
        match closest.base_name().prepend_label(unused.as_str()) {
            Ok(beside) if is_doubtful && self.answer_for_name(ip, apex, &beside, expected).await == answer => Answer::Absent(Absence::Wildcard),
            Ok(_) | Err(_) => answer,
        }
    }

    async fn answer_for_name(&self, ip: IpAddr, apex: &Name, name: &Name, expected: &Expectation) -> Answer {
        let (kind, records) = (expected.key().kind, expected.records());
        let is_proxied = records.is_some_and(RecordSet::is_proxied);
        let is_flattened = records.is_some() && !is_proxied && kind == RecordType::CNAME && self.capabilities().flattens_cnames;
        let is_replaced = is_proxied || is_flattened;
        let answer = match Answer::ask(&self.resolver, ip, apex, name, if is_replaced { RecordType::A } else { kind }).await {
            Answer::Absent(_) if is_replaced => Answer::ask(&self.resolver, ip, apex, name, RecordType::AAAA).await,
            answer => answer,
        };
        match (answer, records.and_then(|records| records.values().first())) {
            (Answer::Served { values, .. }, Some(RData::CNAME(CNAME(target)))) if is_flattened && values.iter().all(|value| value.ip_addr().is_some()) => {
                let addresses = addresses(&self.resolver, target).await;
                addresses.map_or_else(|reason| Answer::Unusable(format!("an address, and those of its target {target} are unknown ({reason})")), |target| Answer::Flattened { values, target })
            }
            (answer, _) => answer,
        }
    }
}
