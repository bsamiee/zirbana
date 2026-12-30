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
use crate::records::{RecordKey, RecordSet, Ttl};
use crate::zones::{Visibility, ZoneClient};

// --- [TYPES] ---------------------------------------------------------------------------

// --- [EXPECTATIONS]

#[derive(Debug, Clone, PartialEq, Eq, Serialize, derive_more::Display)]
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
    #[must_use]
    pub const fn key(&self) -> &RecordKey {
        match self {
            Self::Published(records) | Self::Included(records) | Self::Withdrawn(records) => records.key(),
            Self::Absent(key) => key,
        }
    }

    #[must_use]
    pub fn holds(&self, answer: &Answer) -> bool {
        match (self, answer) {
            (Self::Published(records), Answer::Served { ttl, .. }) => answer.serves(records) && (records.key().kind == RecordType::NS || [Ttl::Automatic, Ttl::Seconds(*ttl)].contains(&records.ttl())),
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
    #[must_use]
    pub fn is_proven(&self) -> bool { self.objections().is_empty() }

    #[must_use]
    pub fn objections(&self) -> Vec<String> {
        let Self { expected, answers: Answers(answers) } = self;
        let unserved = (answers.is_empty() && !expected.is_withdrawal()).then(|| "no name server is named for the zone".to_owned());
        let objections = answers.iter().flat_map(|(server, answers)| match answers {
            Err(reason) => vec![format!("the address of {server} is unknown ({reason})")],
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
        match expected {
            Expectation::Absent(_) => (),
            Expectation::Published(records) | Expectation::Included(records) | Expectation::Withdrawn(records) => write!(line, " {records}")?,
        }
        match self.objections().as_slice() {
            [] => write!(line, " is {expected}"),
            reasons => write!(line, " is not {expected} yet: {}", reasons.iter().format("; ")),
        }
    }
}

// --- [QUESTIONS]

struct Questions<'zone> {
    resolver: &'zone TokioResolver,
    apex: &'zone Name,
    flattens: bool,
}

impl Questions<'_> {
    async fn answers(&self, ip: IpAddr, expected: &[Expectation], concurrent: usize) -> Vec<Answer> {
        let [first, rest @ ..] = expected else { return Vec::new() };
        match self.answer(ip, first).await {
            silent @ Answer::Silent(_) => vec![silent; expected.len()],
            answer => stream::once(ready(answer)).chain(stream::iter(rest).map(|other| self.answer(ip, other)).buffered(concurrent)).collect().await,
        }
    }

    async fn answer(&self, ip: IpAddr, expected: &Expectation) -> Answer {
        let records = match expected {
            Expectation::Absent(key) => return self.ask(ip, &key.name, key.kind).await,
            Expectation::Published(records) | Expectation::Included(records) | Expectation::Withdrawn(records) => records,
        };
        let name = &records.key().name;
        let answer = self.answer_for_name(ip, name, records).await;
        let closest = if name.is_wildcard() { name.base_name() } else { name.clone() };
        let is_doubtful = matches!((expected, &answer), (Expectation::Withdrawn(_), Answer::Served { .. } | Answer::Flattened { .. })) && !expected.holds(&answer) && closest != *self.apex;
        let unused = format!("{:x}", RandomState::new().hash_one(name));
        match closest.base_name().prepend_label(unused.as_str()) {
            Ok(beside) if is_doubtful && self.answer_for_name(ip, &beside, records).await == answer => Answer::Absent(Absence::Wildcard),
            _ => answer,
        }
    }

    async fn answer_for_name(&self, ip: IpAddr, name: &Name, records: &RecordSet) -> Answer {
        let kind = records.key().kind;
        let is_flattened = self.flattens && !records.is_proxied() && kind == RecordType::CNAME;
        let is_replaced = records.is_proxied() || is_flattened;
        let answer = match self.ask(ip, name, if is_replaced { RecordType::A } else { kind }).await {
            Answer::Absent(_) if is_replaced => self.ask(ip, name, RecordType::AAAA).await,
            answer => answer,
        };
        match (answer, records.values().first()) {
            (Answer::Served { values, .. }, Some(RData::CNAME(CNAME(target)))) if is_flattened && values.iter().all(|value| value.ip_addr().is_some()) => {
                let addresses = addresses(self.resolver, target).await;
                addresses.map_or_else(|reason| Answer::Unusable(format!("an address, and those of its target {target} are unknown ({reason})")), |target| Answer::Flattened { values, target })
            }
            (answer, _) => answer,
        }
    }

    async fn ask(&self, ip: IpAddr, name: &Name, kind: RecordType) -> Answer { Answer::ask(self.resolver.options().timeout, ip, self.apex, name, kind).await }
}

// --- [OPERATIONS] ----------------------------------------------------------------------

impl ZoneClient {
    #[must_use]
    pub fn with_resolver(self, resolver: TokioResolver) -> Self { Self { resolver, ..self } }

    #[must_use]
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
        let concurrent = resolver.options().max_active_requests;
        let questions = Questions { resolver, apex: &apex, flattens: self.capabilities().flattens_cnames };
        let share = concurrent.div_ceil(servers.0.len().max(1));
        let answers = servers.ask(concurrent, |ip| questions.answers(ip, &expected, share)).await;
        Ok(expected.into_iter().enumerate().map(|(position, expected)| Propagation { expected, answers: answers.filter_map(|answers| answers.get(position).cloned()) }).collect())
    }

    pub async fn private_resolution(&self, server: SocketAddr, records: &RecordSet) -> Result<Answer, DnsError> {
        let (zone, key) = (&self.zone.observed, records.key());
        zone.check_record_name(key)?;
        (zone.visibility == Some(Visibility::Private)).ok_or_else(|| DnsError::refused(&zone.domain, "a private resolver answers for a private zone"))?;
        let query = Query::query(key.name.clone(), key.kind);
        let reply = exchange(self.resolver.options().timeout, server, query.clone(), true).await.map_err(DnsError::protocol(format_args!("ask {server} for {key}")))?;
        Ok(Answer::of(&query, &reply))
    }
}
