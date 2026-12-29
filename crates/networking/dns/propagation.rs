use core::net::{IpAddr, SocketAddr};
use core::{fmt, future::ready, hash::BuildHasher};
use std::collections::{BTreeMap, BTreeSet, HashMap};
use std::hash::RandomState;

use futures::{StreamExt, stream};
use hickory_resolver::proto::op::{DnsResponse, Query, ResponseCode};
use hickory_resolver::proto::rr::rdata::CNAME;
use hickory_resolver::proto::rr::{Name, RData, Record, RecordType};
use hickory_resolver::{TokioResolver, config::ResolverOpts};
use itertools::Itertools;
use serde::Serialize;

use crate::changes::{Capabilities, RecordSets};
use crate::delegation::{addresses, delegation, exchange};
use crate::records::{RecordKey, RecordSet, Ttl, canonical};
use crate::zones::{Visibility, Zone, ZoneClient};
use crate::{errors::DnsError, records::presentation::PresentationFormat};

// --- [TYPES] ---------------------------------------------------------------------------

// --- [ANSWERS]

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
            (Self::Published(records), Answer::Served { ttl, values }) => {
                let states_ttl = values == records.values() && records.key().kind != RecordType::NS;
                answer.serves(records) && (!states_ttl || [Ttl::Automatic, Ttl::Seconds(*ttl)].contains(&records.ttl()))
            }
            (Self::Included(records), Answer::Served { values, .. }) => records.values().is_subset(values),
            (Self::Published(records) | Self::Included(records), Answer::Flattened { .. }) => answer.serves(records),
            (Self::Withdrawn(records), Answer::Served { values, .. }) => !records.is_proxied() && values.is_disjoint(records.values()),
            (Self::Withdrawn(_) | Self::Absent(_), Answer::Absent(_)) => true,
            (Self::Absent(_), Answer::Served { .. }) | (_, Answer::Flattened { .. } | Answer::Absent(_) | Answer::Unusable(_) | Answer::Silent(_)) => false,
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, derive_more::Display)]
pub enum Answer {
    #[display("{}", format_values(values, Some(*ttl)))]
    Served {
        ttl: u32,
        values: BTreeSet<RData>,
    },
    #[display("{}, and its target has {}", format_values(values, None), if target.is_empty() { "no address".to_owned() } else { target.iter().join(", ") })]
    Flattened {
        values: BTreeSet<RData>,
        target: BTreeSet<IpAddr>,
    },
    Absent(String),
    Unusable(String),
    #[display("nothing ({_0})")]
    Silent(String),
}

impl Answer {
    fn of(query: &Query, reply: &DnsResponse) -> Self {
        let key = RecordKey { name: query.name.clone(), kind: query.query_type };
        let is_asked = |record: &&Record| record.name == key.name && [key.kind, RecordType::CNAME].contains(&record.record_type());
        let held = reply.answers.iter().chain(&reply.authorities).filter(is_asked);
        match (reply.metadata.response_code, held.clone().map(|record| record.ttl).min()) {
            _ if reply.metadata.truncation => Self::Unusable("what is cut short, and TCP gives no other".to_owned()),
            (ResponseCode::NoError | ResponseCode::NXDomain, Some(ttl)) => {
                let values = held.map(|record| canonical(&key, record.data.clone())).collect::<Result<_, _>>();
                values.map_or_else(|error| Self::Unusable(format!("what cannot be read ({error})")), |values| Self::Served { ttl, values })
            }
            (ResponseCode::NoError, None) => Self::Absent("that no such record exists".to_owned()),
            (ResponseCode::NXDomain, None) => Self::Absent("that no such name exists".to_owned()),
            (code, _) => Self::Unusable(code.to_string()),
        }
    }

    fn from_zone(apex: &Name, query: &Query, reply: &DnsResponse) -> Self {
        let owners = |kind| reply.authorities.iter().filter(move |record| record.record_type() == kind).map(|record| &record.name);
        let is_authoritative = reply.metadata.authoritative && owners(RecordType::SOA).all(|owner| apex.zone_of(owner));
        let child = owners(RecordType::NS).find(|owner| *owner != apex && apex.zone_of(owner) && owner.zone_of(&query.name)).filter(|_| !is_authoritative);
        match (Self::of(query, reply), child) {
            (answer, Some(child)) if query.query_type == RecordType::NS && *child == query.name => answer,
            (_, Some(child)) => Self::Absent(format!("that {child} is delegated to other servers")),
            (answer, None) if is_authoritative && (!matches!(answer, Self::Absent(_)) || owners(RecordType::SOA).next().is_some()) => answer,
            (_, None) => Self::Unusable(format!("without authority for the zone ({})", reply.metadata.response_code)),
        }
    }

    #[must_use]
    pub fn serves(&self, records: &RecordSet) -> bool {
        match self {
            Self::Served { values, .. } if records.is_proxied() => values.iter().all(|value| value.ip_addr().is_some()) && values.is_disjoint(records.values()),
            Self::Served { values, .. } => values == records.values(),
            Self::Flattened { values, target } => values.iter().all(|value| value.ip_addr().is_some_and(|ip| target.contains(&ip))),
            Self::Absent(_) | Self::Unusable(_) | Self::Silent(_) => false,
        }
    }
}

#[derive(Debug, Serialize)]
pub struct Propagation {
    pub expected: Expectation,
    pub objections: Vec<String>,
}

impl Propagation {
    #[must_use]
    pub const fn is_proven(&self) -> bool { self.objections.is_empty() }
}

impl fmt::Display for Propagation {
    fn fmt(&self, line: &mut fmt::Formatter<'_>) -> fmt::Result {
        let Self { expected, objections } = self;
        write!(line, "{}", expected.key())?;
        match expected {
            Expectation::Absent(_) => (),
            Expectation::Published(records) | Expectation::Included(records) | Expectation::Withdrawn(records) => {
                write!(line, " {}", format_values(records.values(), records.ttl().seconds()))?;
                if records.is_proxied() {
                    line.write_str(" behind the proxy")?;
                }
            }
        }
        match objections.as_slice() {
            [] => write!(line, " is {expected}"),
            reasons => write!(line, " is not {expected} yet: {}", reasons.iter().format("; ")),
        }
    }
}

// --- [NAME_SERVERS]

struct Responses {
    servers: Result<BTreeMap<Name, Result<BTreeSet<IpAddr>, String>>, String>,
    answers: HashMap<IpAddr, Vec<Answer>>,
}

struct NameServerQuery<'zone> {
    resolver: &'zone TokioResolver,
    apex: &'zone Name,
    flattens: bool,
}

impl NameServerQuery<'_> {
    async fn answers(&self, ip: IpAddr, expected: &[Expectation], concurrent: usize) -> Vec<Answer> {
        let [first, rest @ ..] = expected else { return Vec::new() };
        match self.answer(ip, first).await {
            silent @ Answer::Silent(_) => vec![silent; expected.len()],
            heard => stream::once(ready(heard)).chain(stream::iter(rest).map(|other| self.answer(ip, other)).buffered(concurrent)).collect().await,
        }
    }

    async fn answer(&self, ip: IpAddr, expected: &Expectation) -> Answer {
        let records = match expected {
            Expectation::Absent(key) => return self.ask(ip, &key.name, key.kind).await,
            Expectation::Published(records) | Expectation::Included(records) | Expectation::Withdrawn(records) => records,
        };
        let name = &records.key().name;
        let found = self.answer_for_name(ip, name, records).await;
        let owner = match (expected, &found) {
            (Expectation::Withdrawn(_), Answer::Served { .. } | Answer::Flattened { .. }) if !expected.holds(&found) =>
                if name.is_wildcard() {
                    name.base_name()
                } else {
                    name.clone()
                },
            _ => return found,
        };
        let unused = format!("{:x}", RandomState::new().hash_one(name));
        match owner.base_name().prepend_label(unused.as_str()) {
            Ok(beside) if owner != *self.apex && self.answer_for_name(ip, &beside, records).await == found => Answer::Absent("as a wildcard does for any name".to_owned()),
            _ => found,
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
                let known = addresses(self.resolver, target).await;
                known.map_or_else(|reason| Answer::Unusable(format!("an address, and those of its target {target} are unknown ({reason})")), |target| Answer::Flattened { values, target })
            }
            (answer, _) => answer,
        }
    }

    async fn ask(&self, ip: IpAddr, name: &Name, kind: RecordType) -> Answer {
        let query = Query::query(name.clone(), kind);
        let reply = exchange(self.resolver.options().timeout, SocketAddr::new(ip, 53), query.clone(), false).await;
        reply.map_or_else(|error| Answer::Silent(error.to_string()), |reply| Answer::from_zone(self.apex, &query, &reply))
    }
}

// --- [OPERATIONS] ----------------------------------------------------------------------

async fn query_servers(resolver: &TokioResolver, zone: &Zone, capabilities: Capabilities, expected: &[Expectation]) -> Result<Responses, DnsError> {
    let apex = zone.apex()?;
    expected.iter().try_for_each(|each| zone.check_record_name(each.key()))?;
    zone.require_public()?;
    let servers = delegation(resolver, &apex).await;
    let concurrent = resolver.options().max_active_requests;
    let query = NameServerQuery { resolver, apex: &apex, flattens: capabilities.flattens_cnames };
    let ips = servers.iter().flatten().filter_map(|(_, addresses)| addresses.as_ref().ok()).flatten().copied().collect::<BTreeSet<_>>();
    let share = concurrent.div_ceil(ips.len().max(1));
    let answers = stream::iter(ips).map(async |ip| (ip, query.answers(ip, expected, share).await)).buffer_unordered(concurrent).collect().await;
    Ok(Responses { servers, answers })
}

pub async fn propagation(resolver: &TokioResolver, zone: &Zone, capabilities: Capabilities, expected: Vec<Expectation>) -> Result<Vec<Propagation>, DnsError> {
    let Responses { servers, answers } = query_servers(resolver, zone, capabilities, &expected).await?;
    let seen = expected.into_iter().enumerate().map(|(position, expected)| {
        let objections = match &servers {
            Err(reason) => vec![reason.clone()],
            Ok(servers) if servers.is_empty() && !matches!(expected, Expectation::Withdrawn(_) | Expectation::Absent(_)) => vec!["the parent zone delegates to no name server".to_owned()],
            Ok(servers) => {
                let answered = |held: &BTreeSet<IpAddr>| held.iter().filter_map(|ip| Some((*ip, answers.get(ip)?.get(position)?))).collect::<Vec<_>>();
                servers.iter().flat_map(|(server, addresses)| objections(server, addresses.as_ref().map(answered), &expected)).collect()
            }
        };
        Propagation { expected, objections }
    });
    Ok(seen.collect())
}

fn objections(server: &Name, answers: Result<Vec<(IpAddr, &Answer)>, &String>, expected: &Expectation) -> Vec<String> {
    let is_heard = |answer: &Answer| !matches!(answer, Answer::Silent(_));
    match answers {
        Err(reason) => vec![format!("the address of {server} is unknown ({reason})")],
        Ok(answers) if answers.is_empty() => vec![format!("{server} has no address")],
        Ok(answers) => {
            let is_reached = answers.iter().any(|(_, answer)| is_heard(answer));
            let contradicting = answers.into_iter().filter(|(_, answer)| is_heard(answer) == is_reached && !expected.holds(answer));
            contradicting.map(|(ip, answer)| format!("{server} at {ip} answers {answer}")).collect()
        }
    }
}

impl ZoneClient {
    pub(crate) async fn authoritative(&self, records: &[RecordSet]) -> Result<RecordSets, DnsError> {
        let zone = &self.zone.observed;
        let expected = records.iter().cloned().map(Expectation::Published).collect::<Vec<_>>();
        let Responses { servers, answers } = query_servers(&resolver()?, zone, self.record_capabilities(), &expected).await?;
        let servers = servers.map_err(DnsError::protocol(format_args!("find name servers of {}", zone.domain)))?;
        let sets = records.iter().enumerate().map(|(position, records)| {
            let key = records.key();
            let observed = servers
                .iter()
                .map(|(server, ips)| {
                    let ips = ips.as_ref().map_err(|error| DnsError::protocol(format_args!("locate {server}"))(error.clone()))?;
                    ips.iter()
                        .filter_map(|ip| answers.get(ip)?.get(position))
                        .filter(|answer| !matches!(answer, Answer::Silent(_)))
                        .all_equal_value()
                        .map_err(|_| DnsError::refused(format_args!("{key} on {server}"), "its addresses gave no consistent answer"))
                })
                .collect::<Result<Vec<_>, _>>()?;
            match observed.into_iter().all_equal_value() {
                Ok(Answer::Served { ttl, values }) => RecordSet::new(key.name.clone(), Ttl::Seconds(*ttl), values.iter().cloned()).map(Some),
                Ok(Answer::Absent(_)) => Ok(None),
                Ok(other) => Err(DnsError::protocol(format_args!("read {key}"))(other.to_string())),
                Err(_) => Err(DnsError::refused(key, "the name servers gave no consistent answer")),
            }
        });
        let (sets, unread) = sets.zip(records).filter_map(|(set, records)| set.map_err(|error| (records.key().clone(), error)).transpose()).partition_result();
        Ok(RecordSets { sets, unread })
    }

    pub async fn private_resolution(&self, server: SocketAddr, records: &RecordSet) -> Result<Answer, DnsError> {
        let (zone, key) = (&self.zone.observed, records.key());
        zone.check_record_name(key)?;
        (zone.visibility == Some(Visibility::Private)).ok_or_else(|| DnsError::refused(&zone.domain, "a private resolver answers for a private zone"))?;
        let query = Query::query(key.name.clone(), key.kind);
        let reply = exchange(ResolverOpts::default().timeout, server, query.clone(), true).await.map_err(DnsError::protocol(format_args!("ask {server} for {key}")))?;
        Ok(Answer::of(&query, &reply))
    }
}

fn format_values(values: &BTreeSet<RData>, ttl: Option<u32>) -> impl fmt::Display {
    fmt::from_fn(move |out| {
        write!(out, "{}", values.iter().map(|value| PresentationFormat::ZONE.write(value)).format(", "))?;
        ttl.map_or(Ok(()), |ttl| write!(out, " (TTL {ttl})"))
    })
}

// --- [EXPORTS] -------------------------------------------------------------------------

pub use crate::delegation::resolver;
