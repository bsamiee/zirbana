use core::hash::BuildHasher;
use core::net::{IpAddr, SocketAddr};
use core::time::Duration;
use core::{fmt, iter};
use std::collections::{BTreeMap, BTreeSet, HashMap};
use std::hash::RandomState;

use futures::{StreamExt, stream};
use hickory_resolver::TokioResolver;
use hickory_resolver::config::ResolverOpts;
use hickory_resolver::proto::op::{DnsResponse, Query, ResponseCode};
use hickory_resolver::proto::rr::{Name, RData, Record, RecordType};
use itertools::Itertools;
use serde::Serialize;
use zirbana_accounts::Provider;

use crate::delegation::{delegation, exchange};
use crate::errors::DnsError;
use crate::records::presentation::{TextForm, presentation};
use crate::records::{RecordSet, Ttl, canonical};
use crate::zones::{Visibility, Zone, ZoneClient};

pub use crate::delegation::resolver;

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
}

impl Expectation {
    #[must_use]
    pub const fn records(&self) -> &RecordSet {
        match self {
            Self::Published(records) | Self::Included(records) | Self::Withdrawn(records) => records,
        }
    }

    #[must_use]
    pub fn holds(&self, answer: &Answer) -> bool {
        match (self, answer) {
            (Self::Published(records), Answer::Served { ttl, values }) => {
                let states_ttl = values == records.values() && records.key().kind != RecordType::NS;
                answer.serves(records) && (!states_ttl || [Ttl::Automatic, Ttl::Seconds(*ttl)].contains(&records.ttl()))
            }
            (Self::Included(records), Answer::Served { values, .. }) => records.values().is_subset(values),
            (Self::Withdrawn(records), Answer::Served { values, .. }) => !records.is_proxied() && !stands_in(records, values) && values.is_disjoint(records.values()),
            (Self::Withdrawn(_), Answer::Wildcard | Answer::Absent(_) | Answer::Referred(_)) => true,
            (_, Answer::Wildcard | Answer::Absent(_) | Answer::Referred(_) | Answer::Lame(_) | Answer::Unreadable(_) | Answer::Unavailable(_)) => false,
        }
    }
}

// --- [ANSWERS]

#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub enum Answer {
    Served { ttl: u32, values: BTreeSet<RData> },
    Wildcard,
    Absent(ResponseCode),
    Referred(Name),
    Lame(ResponseCode),
    Unreadable(String),
    Unavailable(String),
}

impl Answer {
    fn of(query: &Query, reply: &DnsResponse) -> Self {
        let code = reply.metadata.response_code;
        let is_asked = |record: &&Record| record.name == query.name && [query.query_type, RecordType::CNAME].contains(&record.record_type());
        let held = reply.answers.iter().chain(&reply.authorities).filter(is_asked);
        match (code, held.clone().map(|record| record.ttl).min()) {
            _ if reply.metadata.truncation => Self::Unreadable("it is cut short, and TCP gives no other".to_owned()),
            (ResponseCode::NoError | ResponseCode::NXDomain, None) => Self::Absent(code),
            (ResponseCode::NoError | ResponseCode::NXDomain, Some(ttl)) => {
                let values = held.map(|record| canonical(record.data.clone())).collect::<Result<_, _>>();
                values.map_or_else(|error| Self::Unreadable(error.to_string()), |values| Self::Served { ttl, values })
            }
            _ => Self::Lame(code),
        }
    }

    fn from_zone(apex: &Name, query: &Query, reply: &DnsResponse) -> Self {
        let owners = |kind| reply.authorities.iter().filter(move |record| record.record_type() == kind).map(|record| &record.name);
        let is_authoritative = reply.metadata.authoritative && owners(RecordType::SOA).all(|owner| apex.zone_of(owner));
        let is_denied = owners(RecordType::SOA).next().is_some();
        match owners(RecordType::NS).find(|owner| *owner != apex && apex.zone_of(owner) && owner.zone_of(&query.name)) {
            _ if is_authoritative => match Self::of(query, reply) {
                Self::Absent(code) if !is_denied => Self::Lame(code),
                answer => answer,
            },
            Some(child) if query.query_type == RecordType::NS && *child == query.name => Self::of(query, reply),
            Some(child) => Self::Referred(child.clone()),
            None => Self::Lame(reply.metadata.response_code),
        }
    }

    #[must_use]
    pub fn serves(&self, records: &RecordSet) -> bool {
        matches!(self, Self::Served { values, .. } if stands_in(records, values) || !records.is_proxied() && values == records.values())
    }
}

impl fmt::Display for Answer {
    fn fmt(&self, line: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Served { ttl, values } => write!(line, "{}", presented(values, Some(*ttl))),
            Self::Wildcard => line.write_str("as a wildcard does for any name"),
            Self::Absent(ResponseCode::NXDomain) => line.write_str("that no such name exists"),
            Self::Absent(_) => line.write_str("that no such record exists"),
            Self::Referred(child) => write!(line, "that {child} is delegated to other servers"),
            Self::Lame(code) => write!(line, "without authority for the zone ({code})"),
            Self::Unreadable(reason) => write!(line, "what cannot be read ({reason})"),
            Self::Unavailable(reason) => write!(line, "nothing ({reason})"),
        }
    }
}

// --- [PROPAGATION]

#[derive(Debug, Serialize)]
pub struct NameServerAnswers {
    pub server: Name,
    pub answers: Result<BTreeMap<IpAddr, Answer>, String>,
}

impl NameServerAnswers {
    fn proves(&self, expected: &Expectation) -> bool { self.answers.as_ref().is_ok_and(|answers| !answers.is_empty()) && self.contradicting(expected).next().is_none() }

    fn contradicting(&self, expected: &Expectation) -> impl Iterator<Item = (&IpAddr, &Answer)> {
        let is_heard = |answer: &Answer| !matches!(answer, Answer::Unavailable(_));
        let is_reached = self.answers.iter().flatten().any(|(_, answer)| is_heard(answer));
        self.answers.iter().flatten().filter(move |(_, answer)| is_heard(answer) == is_reached && !expected.holds(answer))
    }

    fn objection(&self, expected: &Expectation) -> impl fmt::Display {
        fmt::from_fn(move |line| match (&self.server, &self.answers) {
            (server, Err(reason)) => write!(line, "the address of {server} is unknown ({reason})"),
            (server, Ok(answers)) if answers.is_empty() => write!(line, "{server} has no address"),
            (server, Ok(_)) => {
                let contradicting = self.contradicting(expected).collect::<Vec<_>>();
                let alike = contradicting.chunk_by(|(_, left), (_, right)| left == right).filter_map(|alike| Some((alike, alike.first()?.1)));
                let stated = alike.format_with("; ", |(alike, answer), put| put(&format_args!("{server} at {} answers {answer}", alike.iter().map(|(ip, _)| ip).format(", "))));
                write!(line, "{stated}")
            }
        })
    }
}

#[derive(Debug, Serialize)]
pub struct Propagation {
    pub expected: Expectation,
    pub name_servers: Result<Vec<NameServerAnswers>, String>,
}

impl Propagation {
    #[must_use]
    pub fn is_proven(&self) -> bool {
        match &self.name_servers {
            Err(_) => false,
            Ok(servers) if servers.is_empty() => matches!(self.expected, Expectation::Withdrawn(_)),
            Ok(servers) => servers.iter().all(|server| server.proves(&self.expected)),
        }
    }
}

impl fmt::Display for Propagation {
    fn fmt(&self, line: &mut fmt::Formatter<'_>) -> fmt::Result {
        let Self { expected, name_servers } = self;
        let records = expected.records();
        let ttl = if let Ttl::Seconds(seconds) = records.ttl() { Some(seconds) } else { None };
        let proxy = if records.is_proxied() { " behind the proxy" } else { "" };
        write!(line, "{} {}{proxy} is ", records.key(), presented(records.values(), ttl))?;
        match name_servers {
            _ if self.is_proven() => write!(line, "{expected}"),
            Err(reason) => write!(line, "not {expected} yet: {reason}"),
            Ok(servers) if servers.is_empty() => write!(line, "not {expected} yet: the parent zone delegates to no name server"),
            Ok(servers) => {
                let objections = servers.iter().filter(|server| !server.proves(expected)).map(|server| server.objection(expected));
                write!(line, "not {expected} yet: {}", objections.format("; "))
            }
        }
    }
}

// --- [QUESTIONS]

struct Inquiry<'zone> {
    apex: &'zone Name,
    flattens: bool,
    unused: String,
    limit: Duration,
}

impl Inquiry<'_> {
    async fn answers(&self, ip: IpAddr, expected: &[Expectation], concurrent: usize) -> Vec<Answer> {
        let [first, rest @ ..] = expected else { return Vec::new() };
        match self.answer(ip, first).await {
            silent @ Answer::Unavailable(_) => vec![silent; expected.len()],
            answer => {
                let others = stream::iter(rest).map(|other| self.answer(ip, other)).buffered(concurrent);
                iter::once(answer).chain(others.collect::<Vec<_>>().await).collect()
            }
        }
    }

    async fn answer(&self, ip: IpAddr, expected: &Expectation) -> Answer {
        let (records, name) = (expected.records(), &expected.records().key().name);
        match (expected, self.found(ip, name, records).await) {
            (Expectation::Withdrawn(_), found @ Answer::Served { .. }) if !expected.holds(&found) => match self.beside(name) {
                Some(beside) if self.found(ip, &beside, records).await == found => Answer::Wildcard,
                _ => found,
            },
            (_, found) => found,
        }
    }

    async fn found(&self, ip: IpAddr, name: &Name, records: &RecordSet) -> Answer {
        let (kind, other) = match records.key().kind {
            _ if records.is_proxied() => (RecordType::A, None),
            RecordType::CNAME if self.flattens => (RecordType::A, Some(RecordType::AAAA)),
            kind => (kind, None),
        };
        match (self.ask(ip, name, kind).await, other) {
            (Answer::Absent(_), Some(other)) => self.ask(ip, name, other).await,
            (answer, _) => answer,
        }
    }

    async fn ask(&self, ip: IpAddr, name: &Name, kind: RecordType) -> Answer {
        let query = Query::query(name.clone(), kind);
        let reply = exchange(self.limit, SocketAddr::new(ip, 53), query.clone(), false).await;
        reply.map_or_else(|error| Answer::Unavailable(error.to_string()), |reply| Answer::from_zone(self.apex, &query, &reply))
    }

    fn beside(&self, name: &Name) -> Option<Name> {
        let owner = if name.is_wildcard() { name.base_name() } else { name.clone() };
        Some(owner).filter(|owner| owner != self.apex)?.base_name().prepend_label(self.unused.as_str()).ok()
    }
}

// --- [OPERATIONS] ----------------------------------------------------------------------

pub async fn propagation(resolver: &TokioResolver, zone: &Zone, expected: Vec<Expectation>) -> Result<Vec<Propagation>, DnsError> {
    let apex = zone.apex()?;
    expected.iter().try_for_each(|expected| zone.holding(expected.records().key()).map(drop))?;
    (zone.visibility != Some(Visibility::Private)).ok_or_else(|| DnsError::refused(&zone.domain, "public name servers do not serve a private zone"))?;
    let (limit, concurrent) = (resolver.options().timeout, resolver.options().max_active_requests);
    let servers = async {
        let delegation = delegation(resolver, &apex).await?;
        let addressed = stream::iter(&delegation.servers).map(async |server| {
            let addresses = delegation.addresses(resolver, server).await.map_err(|error| error.to_string());
            (server.clone(), addresses)
        });
        Ok::<_, String>(addressed.buffered(concurrent).collect::<Vec<_>>().await)
    };
    let servers = servers.await;
    let ips = servers.iter().flatten().filter_map(|(_, addresses)| addresses.as_ref().ok()).flatten().copied().collect::<BTreeSet<_>>();
    let inquiry = Inquiry { apex: &apex, flattens: zone.provider == Some(Provider::Cloudflare), unused: format!("{:x}", RandomState::new().hash_one(&apex)), limit };
    let share = concurrent.div_ceil(ips.len().max(1));
    let answers = stream::iter(ips)
        .map(async |ip| (ip, inquiry.answers(ip, &expected, share).await))
        .buffer_unordered(concurrent)
        .collect::<HashMap<_, _>>()
        .await;
    let seen = expected.into_iter().enumerate().map(|(position, expected)| {
        let answered = |addresses: BTreeSet<IpAddr>| addresses.into_iter().filter_map(|ip| Some((ip, answers.get(&ip)?.get(position)?.clone()))).collect();
        let name_servers = servers.clone().map(|servers| servers.into_iter().map(|(server, addresses)| NameServerAnswers { server, answers: addresses.map(answered) }).collect());
        Propagation { expected, name_servers }
    });
    Ok(seen.collect())
}

impl ZoneClient {
    pub async fn private_resolution(&self, server: SocketAddr, records: &RecordSet) -> Result<Answer, DnsError> {
        let (zone, key) = (&self.zone.observed, records.key());
        zone.holding(key)?;
        (zone.visibility == Some(Visibility::Private)).ok_or_else(|| DnsError::refused(&zone.domain, "a private resolver answers for a private zone"))?;
        let query = Query::query(key.name.clone(), key.kind);
        let reply = exchange(ResolverOpts::default().timeout, server, query.clone(), true).await.map_err(DnsError::exchange(format!("ask {server} for {key}")))?;
        Ok(Answer::of(&query, &reply))
    }
}

fn stands_in(records: &RecordSet, values: &BTreeSet<RData>) -> bool {
    let is_replaced = records.is_proxied() || records.key().kind == RecordType::CNAME;
    is_replaced && values.iter().all(|value| value.ip_addr().is_some()) && values.is_disjoint(records.values())
}

fn presented(values: &BTreeSet<RData>, ttl: Option<u32>) -> impl fmt::Display {
    fmt::from_fn(move |line| {
        write!(line, "{}", values.iter().map(|value| presentation(value, TextForm::ZONE)).format(", "))?;
        ttl.iter().try_for_each(|ttl| write!(line, " (TTL {ttl})"))
    })
}
