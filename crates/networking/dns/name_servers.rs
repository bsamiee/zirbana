use core::net::{IpAddr, SocketAddr};
use core::{fmt, time::Duration};
use std::collections::{BTreeMap, BTreeSet, HashMap};

use futures::{FutureExt, StreamExt, stream};
use hickory_resolver::net::xfer::{DnsHandle, DnsRequestSender, FirstAnswer};
use hickory_resolver::proto::op::{DnsRequest, DnsRequestOptions, DnsResponse, Query, ResponseCode};
use hickory_resolver::proto::rr::rdata::NS;
use hickory_resolver::proto::rr::{Name, RData, Record, RecordType};
use hickory_resolver::{TokioResolver, config::ResolveHosts, net::NetError, net::runtime::TokioRuntimeProvider, net::tcp::TcpClientStream, net::udp::UdpClientStream};
use itertools::{AllEqualValueError, Itertools};
use serde::Serialize;

use crate::errors::DnsError;
use crate::records::{RecordKey, RecordSet, canonical, presentation::PresentationFormat};

// --- [TYPES] ---------------------------------------------------------------------------

// --- [SERVERS]

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum Servers {
    Delegated,
    Listed,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct NameServers(pub BTreeMap<Name, Result<BTreeSet<IpAddr>, String>>);

impl NameServers {
    pub(crate) async fn locate(resolver: &TokioResolver, names: BTreeSet<Name>, glue: &BTreeMap<Name, BTreeSet<IpAddr>>) -> Self {
        let located = stream::iter(names).map(async |server| {
            let addresses = match glue.get(&server) {
                Some(addresses) => Ok(addresses.clone()),
                None => addresses(resolver, &server).await,
            };
            (server, addresses)
        });
        Self(located.buffered(resolver.options().max_active_requests).collect().await)
    }

    pub(crate) fn includes(&self, server: &Name, addresses: &Result<BTreeSet<IpAddr>, String>) -> Result<bool, String> {
        match addresses {
            _ if self.0.contains_key(server) => Ok(true),
            Err(reason) => Err(format!("the address of {server} is unknown ({reason})")),
            Ok(addresses) if self.0.values().flatten().any(|own| !own.is_disjoint(addresses)) => Ok(true),
            Ok(_) => self.0.iter().find_map(|(name, own)| own.as_ref().err().map(|reason| format!("the address of {name} is unknown ({reason})"))).map_or(Ok(false), Err),
        }
    }

    pub(crate) async fn ask<T: Clone, Asking: Future<Output = T>>(&self, concurrent: usize, question: impl Fn(IpAddr) -> Asking) -> Answers<T> {
        let ips = self.0.values().flatten().flatten().copied().collect::<BTreeSet<_>>();
        let answers = stream::iter(ips).map(|ip| question(ip).map(move |answer| (ip, answer))).buffer_unordered(concurrent).collect::<HashMap<_, _>>().await;
        let by_server = self.0.iter().map(|(server, addresses)| {
            let answers_of = |addresses: &BTreeSet<IpAddr>| addresses.iter().filter_map(|ip| Some((*ip, answers.get(ip)?.clone()))).collect();
            (server.clone(), addresses.as_ref().map(answers_of).map_err(Clone::clone))
        });
        Answers(by_server.collect())
    }
}

// --- [ANSWERS]

#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct Answers<T = Answer>(pub BTreeMap<Name, Result<BTreeMap<IpAddr, T>, String>>);

impl<T> Answers<T> {
    pub(crate) fn filter_map<U>(&self, read: impl Fn(&T) -> Option<U>) -> Answers<U> {
        let by_server = self.0.iter().map(|(server, answers)| {
            let read_all = |answers: &BTreeMap<IpAddr, T>| answers.iter().filter_map(|(ip, answer)| Some((*ip, read(answer)?))).collect();
            (server.clone(), answers.as_ref().map(read_all).map_err(Clone::clone))
        });
        Answers(by_server.collect())
    }
}

impl Answers {
    pub fn agreed(&self) -> Result<&Answer, String> {
        let by_server = self.0.iter().map(|(server, answers)| {
            let answers = answers.as_ref().map_err(|reason| format!("the address of {server} is unknown ({reason})"))?;
            let first = answers.values().filter(|answer| !matches!(answer, Answer::Silent(_))).chain(answers.values()).next();
            let first = first.ok_or_else(|| format!("{server} has no address"))?;
            let is_agreed = answers.values().all(|answer| answer == first || matches!(answer, Answer::Silent(_)));
            is_agreed.then_some((server, first)).ok_or_else(|| format!("the addresses of {server} answer differently"))
        });
        let answers = by_server.collect::<Result<Vec<_>, _>>()?;
        match answers.iter().map(|(_, answer)| *answer).all_equal_value() {
            Ok(answer) => Ok(answer),
            Err(AllEqualValueError(None)) => Err("no name server is known".to_owned()),
            Err(AllEqualValueError(Some(_))) => Err(format!("its name servers answer differently: {}", answers.iter().map(|(server, answer)| format!("{server} answers {answer}")).format("; "))),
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
    Absent(Absence),
    Unusable(String),
    #[display("nothing ({_0})")]
    Silent(String),
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, derive_more::Display)]
pub enum Absence {
    #[display("that no such record exists")]
    Record,
    #[display("that no such name exists")]
    Name,
    #[display("as a wildcard does for any name")]
    Wildcard,
    #[display("that {_0} is delegated to other servers")]
    Delegated(Name),
}

impl Answer {
    pub(crate) async fn ask(limit: Duration, ip: IpAddr, apex: &Name, name: &Name, kind: RecordType) -> Self {
        let query = Query::query(name.clone(), kind);
        let reply = exchange(limit, SocketAddr::new(ip, 53), query.clone(), false).await;
        reply.map_or_else(|error| Self::Silent(error.to_string()), |reply| Self::from_zone(apex, &query, &reply))
    }

    pub(crate) fn of(query: &Query, reply: &DnsResponse) -> Self {
        let key = RecordKey { name: query.name.clone(), kind: query.query_type };
        let is_answer = |record: &&Record| record.name == key.name && [key.kind, RecordType::CNAME].contains(&record.record_type());
        let records = reply.answers.iter().chain(&reply.authorities).filter(is_answer);
        match (reply.metadata.response_code, records.clone().map(|record| record.ttl).min()) {
            _ if reply.metadata.truncation => Self::Unusable("what is cut short, and TCP gives no other".to_owned()),
            (ResponseCode::NoError | ResponseCode::NXDomain, Some(ttl)) => {
                let values = records.map(|record| canonical(&key, record.data.clone())).collect::<Result<_, _>>();
                values.map_or_else(|error| Self::Unusable(format!("what cannot be read ({error})")), |values| Self::Served { ttl, values })
            }
            (ResponseCode::NoError, None) => Self::Absent(Absence::Record),
            (ResponseCode::NXDomain, None) => Self::Absent(Absence::Name),
            (code, _) => Self::Unusable(code.to_string()),
        }
    }

    fn from_zone(apex: &Name, query: &Query, reply: &DnsResponse) -> Self {
        let owners = |kind| reply.authorities.iter().filter(move |record| record.record_type() == kind).map(|record| &record.name);
        let is_authoritative = reply.metadata.authoritative && owners(RecordType::SOA).all(|owner| apex.zone_of(owner));
        let child = owners(RecordType::NS).find(|owner| *owner != apex && apex.zone_of(owner) && owner.zone_of(&query.name)).filter(|_| !is_authoritative);
        match (Self::of(query, reply), child) {
            (answer, Some(child)) if query.query_type == RecordType::NS && *child == query.name => answer,
            (_, Some(child)) => Self::Absent(Absence::Delegated(child.to_lowercase())),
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

// --- [OPERATIONS] ----------------------------------------------------------------------

// --- [RESOLUTION]

pub fn resolver() -> Result<TokioResolver, DnsError> {
    TokioResolver::builder_tokio()
        .and_then(|mut builder| {
            builder.options_mut().use_hosts_file = ResolveHosts::Never;
            builder.build()
        })
        .map_err(DnsError::protocol("open the system resolver"))
}

pub(crate) async fn lookup(resolver: &TokioResolver, apex: &Name) -> Result<Vec<String>, DnsError> {
    let response = resolver.ns_lookup(apex.clone()).await.map_err(DnsError::protocol(format_args!("resolve the name servers of {apex}")))?;
    Ok(name_servers(response.answers(), apex).iter().map(Name::to_ascii).collect())
}

pub(crate) async fn addresses(resolver: &TokioResolver, name: &Name) -> Result<BTreeSet<IpAddr>, String> {
    match resolver.lookup_ip(name.clone()).await {
        Ok(lookup) => Ok(lookup.iter().collect()),
        Err(error) if error.is_no_records_found() => Ok(BTreeSet::new()),
        Err(error) => Err(error.to_string()),
    }
}

pub(crate) fn name_servers<'record>(records: impl IntoIterator<Item = &'record Record>, owner: &Name) -> BTreeSet<Name> {
    let server = |record: &Record| match &record.data {
        RData::NS(NS(server)) if record.name == *owner => Some(server.to_lowercase()),
        _ => None,
    };
    records.into_iter().filter_map(server).collect()
}

// --- [EXCHANGES]

pub(crate) async fn exchange(limit: Duration, address: SocketAddr, query: Query, is_recursive: bool) -> Result<DnsResponse, NetError> {
    let runtime = TokioRuntimeProvider::default();
    let mut options = DnsRequestOptions::default();
    options.recursion_desired = is_recursive;
    let request = DnsRequest::from_query(query, options);
    let reply = UdpClientStream::builder(address, runtime.clone()).with_timeout(Some(limit)).build().send_message(request.clone()).first_answer().await?;
    if !reply.metadata.truncation {
        return Ok(reply);
    }
    let whole = async { TcpClientStream::exchange(address, None, limit, None, runtime.clone()).await?.send(request).first_answer().await };
    whole.await.or(Ok(reply))
}

// --- [PRESENTATION]

fn format_values(values: &BTreeSet<RData>, ttl: Option<u32>) -> impl fmt::Display {
    fmt::from_fn(move |out| {
        write!(out, "{}", values.iter().map(|value| PresentationFormat::ZONE.write(value)).format(", "))?;
        ttl.map_or(Ok(()), |ttl| write!(out, " (TTL {ttl})"))
    })
}
