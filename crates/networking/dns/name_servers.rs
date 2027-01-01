use core::net::{IpAddr, SocketAddr};
use std::collections::{BTreeMap, BTreeSet, HashMap};

use futures::{FutureExt, StreamExt, stream};
use hickory_resolver::net::xfer::{DnsHandle, DnsRequestSender, FirstAnswer};
use hickory_resolver::proto::op::{DnsRequest, DnsRequestOptions, DnsResponse, Query, ResponseCode};
use hickory_resolver::proto::rr::rdata::NS;
use hickory_resolver::proto::rr::{Name, RData, Record, RecordType};
use hickory_resolver::{TokioResolver, config::ResolveHosts, net::NetError, net::runtime::TokioRuntimeProvider, net::tcp::TcpClientStream, net::udp::UdpClientStream};
use itertools::{Either, Itertools};
use serde::Serialize;

use crate::errors::DnsError;
use crate::records::{canonical, presentation::PresentationFormat};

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
                None => addresses(resolver, &server).await.map_err(|reason| format!("the address of {server} is unknown ({reason})")),
            };
            (server, addresses)
        });
        Self(located.buffered(resolver.options().max_active_requests).collect().await)
    }

    pub(crate) fn includes(&self, server: &Name, addresses: &Result<BTreeSet<IpAddr>, String>) -> Result<bool, String> {
        match addresses {
            _ if self.0.contains_key(server) => Ok(true),
            Err(reason) => Err(reason.clone()),
            Ok(addresses) if self.0.values().flatten().any(|own| !own.is_disjoint(addresses)) => Ok(true),
            Ok(_) => self.0.values().find_map(|own| own.as_ref().err().cloned()).map_or(Ok(false), Err),
        }
    }

    pub(crate) async fn ask<T, Asking: Future<Output = T>>(&self, resolver: &TokioResolver, question: impl Fn(IpAddr) -> Asking) -> HashMap<IpAddr, T> {
        let ips = self.0.values().flatten().flatten().copied().collect::<BTreeSet<_>>();
        stream::iter(ips).map(|ip| question(ip).map(move |answer| (ip, answer))).buffer_unordered(resolver.options().max_active_requests).collect().await
    }

    pub(crate) async fn hear<T: Clone, Asking: Future<Output = Result<T, String>>>(&self, resolver: &TokioResolver, question: impl Fn(IpAddr) -> Asking) -> BTreeMap<Name, Result<T, String>> {
        let replies = self.ask(resolver, question).await;
        let answers = self.answers(|ip| replies.get(ip).cloned()).into_iter();
        answers.filter_map(|(server, answers)| Some((server, answers.map(|answers| answers.into_values().next()).transpose()?))).collect()
    }

    pub(crate) fn answers<T>(&self, reply: impl Fn(&IpAddr) -> Option<Result<T, String>>) -> BTreeMap<Name, Result<BTreeMap<IpAddr, T>, String>> {
        let heard = |server: &Name, addresses: &BTreeSet<IpAddr>| {
            let replies = addresses.iter().filter_map(|ip| Some((*ip, reply(ip)?)));
            let (answers, failures): (BTreeMap<_, _>, BTreeSet<_>) = replies.partition_map(|(ip, reply)| reply.map_or_else(Either::Right, |answer| Either::Left((ip, answer))));
            let reason = || if failures.is_empty() { "it has no address".to_owned() } else { failures.iter().join(", ") };
            if answers.is_empty() { Err(format!("{server} gives no answer ({})", reason())) } else { Ok(answers) }
        };
        self.0.iter().map(|(server, addresses)| (server.clone(), addresses.as_ref().map_err(Clone::clone).and_then(|addresses| heard(server, addresses)))).collect()
    }
}

// --- [ANSWERS]

#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct Answers(pub BTreeMap<Name, Result<BTreeMap<IpAddr, Answer>, String>>);

impl Answers {
    pub(crate) fn agreed(&self) -> Result<&Answer, String> {
        let heard = self.0.iter().map(|(server, answers)| Ok((server, answers.as_ref()?))).collect::<Result<Vec<_>, &String>>().map_err(Clone::clone)?;
        heard.iter().flat_map(|(_, answers)| answers.values()).all_equal_value().map_err(|unequal| {
            let answers = heard.iter().map(|(server, answers)| format!("{server} answers {}", answers.values().format(" and ")));
            unequal.0.map_or_else(|| "no name server is known".to_owned(), |_| format!("its name servers do not answer alike: {}", answers.format("; ")))
        })
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, derive_more::Display)]
pub enum Answer {
    #[display("{} (TTL {ttl})", values.iter().map(|value| PresentationFormat::ZONE.write(value)).format(", "))]
    Served {
        ttl: u32,
        values: BTreeSet<RData>,
    },
    #[display("that no such record exists")]
    Absent,
    #[display("that {_0} is delegated to other servers")]
    Delegated(Name),
    Unusable(String),
}

impl Answer {
    pub(crate) async fn ask(resolver: &TokioResolver, ip: IpAddr, apex: &Name, name: &Name, kind: RecordType) -> Result<Self, String> {
        let query = Query::query(name.clone(), kind);
        let reply = exchange(resolver, ip, query.clone()).await;
        reply.map(|reply| Self::from_zone(apex, &query, &reply)).map_err(|error| error.to_string())
    }

    fn of(query: &Query, reply: &DnsResponse) -> Self {
        let is_answer = |record: &&Record| record.name == query.name && [query.query_type, RecordType::CNAME].contains(&record.record_type());
        let records = reply.answers.iter().chain(&reply.authorities).filter(is_answer);
        match (reply.metadata.response_code, records.clone().map(|record| record.ttl).min()) {
            _ if reply.metadata.truncation => Self::Unusable("what is cut short, and TCP gives no other".to_owned()),
            (ResponseCode::NoError | ResponseCode::NXDomain, Some(ttl)) => {
                let values = records.map(|record| canonical(&record.name, record.data.clone())).collect::<Result<_, _>>();
                values.map_or_else(|error| Self::Unusable(format!("what cannot be read ({error})")), |values| Self::Served { ttl, values })
            }
            (ResponseCode::NoError | ResponseCode::NXDomain, None) => Self::Absent,
            (code, _) => Self::Unusable(code.to_string()),
        }
    }

    fn from_zone(apex: &Name, query: &Query, reply: &DnsResponse) -> Self {
        let owners = |kind| reply.authorities.iter().filter(move |record| record.record_type() == kind).map(|record| &record.name);
        let is_authoritative = reply.metadata.authoritative && owners(RecordType::SOA).all(|owner| apex.zone_of(owner));
        let child = owners(RecordType::NS).find(|owner| *owner != apex && apex.zone_of(owner) && owner.zone_of(&query.name)).filter(|_| !is_authoritative);
        match (Self::of(query, reply), child) {
            (answer, Some(child)) if query.query_type == RecordType::NS && *child == query.name => answer,
            (_, Some(child)) => Self::Delegated(child.to_lowercase()),
            (answer, None) if is_authoritative && (answer != Self::Absent || owners(RecordType::SOA).next().is_some()) => answer,
            (_, None) => Self::Unusable(format!("without authority for the zone ({})", reply.metadata.response_code)),
        }
    }
}

// --- [OPERATIONS] ----------------------------------------------------------------------

pub fn resolver() -> Result<TokioResolver, DnsError> {
    TokioResolver::builder_tokio()
        .and_then(|mut builder| {
            builder.options_mut().use_hosts_file = ResolveHosts::Never;
            builder.build()
        })
        .map_err(DnsError::protocol("open the system resolver"))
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

pub(crate) async fn exchange(resolver: &TokioResolver, ip: IpAddr, query: Query) -> Result<DnsResponse, NetError> {
    let (address, limit, runtime) = (SocketAddr::new(ip, 53), resolver.options().timeout, TokioRuntimeProvider::default());
    let mut options = DnsRequestOptions::default();
    options.recursion_desired = false;
    let request = DnsRequest::from_query(query, options);
    let reply = UdpClientStream::builder(address, runtime.clone()).with_timeout(Some(limit)).build().send_message(request.clone()).first_answer().await?;
    if !reply.metadata.truncation {
        return Ok(reply);
    }
    let whole = async { TcpClientStream::exchange(address, None, limit, None, runtime.clone()).await?.send(request).first_answer().await };
    whole.await.or(Ok(reply))
}
