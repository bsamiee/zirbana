use core::hash::BuildHasher;
use core::net::{IpAddr, SocketAddr};
use core::{fmt, iter, slice};
use std::collections::{BTreeMap, BTreeSet, HashMap};
use std::hash::RandomState;

use futures::{StreamExt, stream};
use hickory_resolver::net::NetError;
use hickory_resolver::proto::op::{DnsResponse, Query, ResponseCode};
use hickory_resolver::proto::rr::{Name, RData, Record, RecordType};
use itertools::{Itertools, iproduct};
use serde::Serialize;
use zirbana_accounts::Provider;

use crate::delegation::{delegation, exchange, resolver};
use crate::errors::DnsError;
use crate::records::presentation::{TextForm, presentation};
use crate::records::{RecordSet, Ttl, absolute_data};
use crate::zones::{Visibility, Zone, ZoneClient};

// --- [TYPES] ---------------------------------------------------------------------------

// --- [ANSWERS]

#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub enum Answer {
    Served { ttl: u32, values: BTreeSet<RData> },
    Wildcard { ttl: u32, values: BTreeSet<RData> },
    Absent { code: ResponseCode, negative_ttl: Option<u32> },
    Lame(ResponseCode),
    Unavailable(String),
}

impl Answer {
    fn of(authority: Option<&Name>, query: &Query, reply: &DnsResponse) -> Self {
        let code = reply.metadata.response_code;
        let cites = |owner: &Name, kind: RecordType| reply.authorities.iter().any(|record| record.name == *owner && record.record_type() == kind);
        let is_delegating = |apex: &Name| query.query_type == RecordType::NS && query.name != *apex && cites(&query.name, RecordType::NS);
        let is_authoritative = authority.is_none_or(|apex| reply.metadata.authoritative || is_delegating(apex));
        let is_denied = || authority.is_none_or(|apex| cites(apex, RecordType::SOA));
        let is_asked = |record: &&Record| record.name == query.name && [query.query_type, RecordType::CNAME].contains(&record.record_type());
        let held = reply.answers.iter().chain(&reply.authorities).filter(is_asked);
        match (code, held.clone().map(|record| record.ttl).min()) {
            (ResponseCode::NoError | ResponseCode::NXDomain, Some(ttl)) if is_authoritative => {
                let values = held.map(|record| absolute_data(record.data.clone())).collect::<Result<BTreeSet<_>, _>>();
                values.map_or_else(|error| Self::Unavailable(error.to_string()), |values| Self::Served { ttl, values })
            }
            (ResponseCode::NoError | ResponseCode::NXDomain, None) if is_authoritative && is_denied() => Self::Absent { code, negative_ttl: reply.negative_ttl() },
            _ => Self::Lame(code),
        }
    }

    fn with(self, other: Self) -> Self {
        match (self, other) {
            (unproven @ (Self::Lame(_) | Self::Unavailable(_)), _) | (_, unproven @ (Self::Lame(_) | Self::Unavailable(_))) => unproven,
            (Self::Served { ttl, values }, Self::Served { ttl: other, values: others }) => Self::Served { ttl: ttl.min(other), values: &values | &others },
            (held @ (Self::Served { .. } | Self::Wildcard { .. }), _) | (_, held @ (Self::Served { .. } | Self::Wildcard { .. })) => held,
            (absent @ Self::Absent { .. }, Self::Absent { .. }) => absent,
        }
    }

    #[must_use]
    pub fn serves(&self, records: &RecordSet) -> bool {
        self.held().is_some_and(|(_, values)| stands_in(records, values) || !records.is_proxied() && values == records.values())
    }

    const fn held(&self) -> Option<(u32, &BTreeSet<RData>)> {
        match self {
            Self::Served { ttl, values } | Self::Wildcard { ttl, values } => Some((*ttl, values)),
            Self::Absent { .. } | Self::Lame(_) | Self::Unavailable(_) => None,
        }
    }
}

impl fmt::Display for Answer {
    fn fmt(&self, line: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Served { ttl, values } => write!(line, "{}", presented(values, Some(*ttl))),
            Self::Wildcard { ttl, values } => write!(line, "{} from a wildcard", presented(values, Some(*ttl))),
            Self::Absent { code: ResponseCode::NXDomain, .. } => line.write_str("that no such name exists"),
            Self::Absent { .. } => line.write_str("that no such record exists"),
            Self::Lame(code) => write!(line, "without authority for the zone ({code})"),
            Self::Unavailable(reason) => write!(line, "nothing ({reason})"),
        }
    }
}

// --- [NAME_SERVERS]

#[derive(Debug, Serialize)]
pub struct NameServerAnswers {
    pub server: Name,
    pub answers: Result<BTreeMap<IpAddr, Answer>, String>,
}

impl NameServerAnswers {
    fn decisive(&self) -> Vec<(&IpAddr, &Answer)> {
        let (silent, heard) = self.answers.iter().flatten().partition::<Vec<_>, _>(|(_, answer)| matches!(answer, Answer::Unavailable(_)));
        if heard.is_empty() { silent } else { heard }
    }
}

impl fmt::Display for NameServerAnswers {
    fn fmt(&self, line: &mut fmt::Formatter<'_>) -> fmt::Result {
        let Self { server, answers } = self;
        match answers {
            Err(reason) => write!(line, "the address of {server} is unknown ({reason})"),
            Ok(answers) if answers.is_empty() => write!(line, "{server} has no address"),
            Ok(_) => {
                let decisive = self.decisive();
                let alike = decisive.chunk_by(|(_, left), (_, right)| left == right).filter_map(|alike| Some((alike, alike.first()?.1)));
                let stated = alike.format_with("; ", |(alike, answer), put| put(&format_args!("{server} at {} answers {answer}", alike.iter().map(|(ip, _)| ip).format(", "))));
                write!(line, "{stated}")
            }
        }
    }
}

// --- [PROPAGATION]

#[derive(Debug, Serialize)]
pub struct Propagation {
    pub records: RecordSet,
    pub delegated: Result<BTreeSet<Name>, String>,
    pub name_servers: Vec<NameServerAnswers>,
}

impl Propagation {
    #[must_use]
    pub fn is_published(&self) -> bool {
        let is_replaced = |values: &BTreeSet<RData>| values != self.records.values() || self.records.key().kind == RecordType::NS;
        let is_lasting = |(ttl, values): (u32, &BTreeSet<RData>)| is_replaced(values) || [Ttl::Automatic, Ttl::Seconds(ttl)].contains(&self.records.ttl());
        self.everywhere(|answer| answer.serves(&self.records) && answer.held().is_some_and(is_lasting))
    }

    #[must_use]
    pub fn is_withdrawn(&self) -> bool {
        let is_gone = |answer: &Answer| match answer {
            Answer::Absent { .. } | Answer::Wildcard { .. } => true,
            Answer::Served { values, .. } => !self.records.is_proxied() && !stands_in(&self.records, values) && values.is_disjoint(self.records.values()),
            Answer::Lame(_) | Answer::Unavailable(_) => false,
        };
        self.delegated.as_ref().is_ok_and(BTreeSet::is_empty) || self.everywhere(is_gone)
    }

    #[must_use]
    pub fn contains(&self, values: &BTreeSet<RData>) -> bool { self.everywhere(|answer| answer.held().is_some_and(|(_, held)| values.is_subset(held))) }

    fn everywhere(&self, holds: impl Fn(&Answer) -> bool) -> bool {
        let is_reached = |server: &NameServerAnswers| {
            let decisive = server.decisive();
            !decisive.is_empty() && decisive.iter().all(|(_, answer)| holds(answer))
        };
        !self.name_servers.is_empty() && self.name_servers.iter().all(is_reached)
    }
}

impl fmt::Display for Propagation {
    fn fmt(&self, line: &mut fmt::Formatter<'_>) -> fmt::Result {
        let Self { records, delegated, name_servers } = self;
        let ttl = if let Ttl::Seconds(seconds) = records.ttl() { Some(seconds) } else { None };
        let proxy = if records.is_proxied() { " behind the proxy" } else { "" };
        write!(line, "{} {}{proxy}: ", records.key(), presented(records.values(), ttl))?;
        match delegated {
            Err(reason) => line.write_str(reason),
            Ok(servers) if servers.is_empty() => line.write_str("the parent zone delegates to no name server"),
            Ok(_) => write!(line, "{}", name_servers.iter().format("; ")),
        }
    }
}

// --- [QUESTIONS]

struct Question<'set> {
    records: &'set RecordSet,
    kinds: &'set [RecordType],
    beside: Option<Name>,
}

impl<'set> Question<'set> {
    fn new(apex: &Name, unused: &str, flattens: bool, records: &'set RecordSet) -> Self {
        let key = records.key();
        let kinds: &[RecordType] = match key.kind {
            _ if records.is_proxied() => &[RecordType::A, RecordType::AAAA],
            RecordType::CNAME if flattens => &[RecordType::CNAME, RecordType::A, RecordType::AAAA],
            _ => slice::from_ref(&key.kind),
        };
        let owner = if key.name.is_wildcard() { key.name.base_name() } else { key.name.clone() };
        let beside = Some(owner).filter(|owner| owner != apex).and_then(|owner| owner.base_name().prepend_label(unused).ok());
        Self { records, kinds, beside }
    }

    fn queries(&self) -> impl Iterator<Item = Query> {
        iproduct!(iter::once(&self.records.key().name).chain(&self.beside), self.kinds).map(|(name, kind)| Query::query(name.clone(), *kind))
    }

    fn answer(&self, apex: &Name, ip: IpAddr, replies: &HashMap<(IpAddr, Query), Result<DnsResponse, NetError>>) -> Option<Answer> {
        let answer = |name: &Name| {
            let asked = self.kinds.iter().filter_map(|kind| replies.get_key_value(&(ip, Query::query(name.clone(), *kind))));
            let read = |((_, query), reply): (&(IpAddr, Query), &Result<DnsResponse, NetError>)| match reply {
                Ok(reply) => Answer::of(Some(apex), query, reply),
                Err(error) => Answer::Unavailable(error.to_string()),
            };
            asked.map(read).reduce(Answer::with)
        };
        match (answer(&self.records.key().name)?, self.beside.as_ref().and_then(answer)) {
            (Answer::Served { ttl, values }, Some(Answer::Served { ttl: other, values: others })) if ttl == other && values == others => Some(Answer::Wildcard { ttl, values }),
            (answer, _) => Some(answer),
        }
    }
}

// --- [OPERATIONS] ----------------------------------------------------------------------

impl ZoneClient {
    pub async fn private_resolution(&self, server: SocketAddr, records: &RecordSet) -> Result<Answer, DnsError> {
        let (zone, key) = (&self.zone.observed, records.key());
        zone.holding(key)?;
        (zone.visibility == Some(Visibility::Private)).ok_or_else(|| DnsError::refused(&zone.domain, "a private resolver answers for a private zone"))?;
        let (limit, query) = (resolver()?.options().timeout, Query::query(key.name.clone(), key.kind));
        let reply = exchange(limit, server, query.clone(), true).await.map_err(DnsError::exchange(format!("ask {server} for {key}")))?;
        Ok(Answer::of(None, &query, &reply))
    }
}

pub async fn propagation(zone: &Zone, sets: &[RecordSet]) -> Result<Vec<Propagation>, DnsError> {
    let apex = zone.apex()?;
    sets.iter().try_for_each(|set| zone.holding(set.key()).map(drop))?;
    (zone.visibility != Some(Visibility::Private)).ok_or_else(|| DnsError::refused(&zone.domain, "public name servers do not serve a private zone"))?;
    let [_, ..] = sets else { return Ok(Vec::new()) };
    let resolver = resolver()?;
    let (limit, concurrent) = (resolver.options().timeout, resolver.options().max_active_requests);
    let found = delegation(&resolver, &apex).await;
    let delegated = found.as_ref().map(|found| found.servers.clone()).map_err(Clone::clone);
    let delegation = found.unwrap_or_default();
    let places = stream::iter(delegation.servers.iter().cloned())
        .map(async |server| {
            let addresses = delegation.addresses(&resolver, &server).await.map_err(|error| error.to_string());
            (server, addresses)
        })
        .buffered(concurrent)
        .collect::<Vec<_>>()
        .await;
    let (unused, flattens) = (format!("{:x}", RandomState::new().hash_one(&apex)), zone.provider == Some(Provider::Cloudflare));
    let questions = sets.iter().map(|records| Question::new(&apex, &unused, flattens, records)).collect::<Vec<_>>();
    let queries = questions.iter().flat_map(Question::queries).unique().collect::<Vec<_>>();
    let ips = places.iter().filter_map(|(_, addresses)| addresses.as_ref().ok()).flatten().copied().unique().collect::<Vec<_>>();
    let replies = stream::iter(iproduct!(queries, ips))
        .map(async |(query, ip)| {
            let reply = exchange(limit, SocketAddr::new(ip, 53), query.clone(), false).await;
            ((ip, query), reply)
        })
        .buffer_unordered(concurrent)
        .collect::<HashMap<_, _>>()
        .await;
    let seen = questions.iter().map(|question| {
        let answered = |addresses: BTreeSet<IpAddr>| addresses.into_iter().filter_map(|ip| Some((ip, question.answer(&apex, ip, &replies)?))).collect();
        let name_servers = places.iter().cloned().map(|(server, addresses)| NameServerAnswers { server, answers: addresses.map(answered) });
        Propagation { records: question.records.clone(), delegated: delegated.clone(), name_servers: name_servers.collect() }
    });
    Ok(seen.collect())
}

fn stands_in(records: &RecordSet, values: &BTreeSet<RData>) -> bool {
    let is_replaced = records.is_proxied() || records.key().kind == RecordType::CNAME;
    is_replaced && values.iter().all(|value| value.ip_addr().is_some()) && values.is_disjoint(records.values())
}

fn presented(values: &BTreeSet<RData>, ttl: Option<u32>) -> impl fmt::Display {
    fmt::from_fn(move |line| {
        write!(line, "{}", values.iter().map(|value| presentation(value, TextForm::Zone)).format(", "))?;
        ttl.iter().try_for_each(|ttl| write!(line, " (TTL {ttl})"))
    })
}
