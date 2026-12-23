use core::net::{IpAddr, SocketAddr};
use core::time::Duration;
use std::collections::{BTreeMap, BTreeSet, HashMap};
use std::pin::pin;

use futures::future::{Either, join_all, select};
use futures::{StreamExt, stream};
use hickory_resolver::TokioResolver;
use hickory_resolver::net::client::Client;
use hickory_resolver::net::runtime::TokioRuntimeProvider;
use hickory_resolver::net::tcp::TcpClientStream;
use hickory_resolver::net::udp::UdpClientStream;
use hickory_resolver::net::{DnsError, DnsHandle, NetError};
use hickory_resolver::proto::op::{DnsRequestOptions, DnsResponse, Query, ResponseCode};
use itertools::Itertools;
use serde::Serialize;
use tokio::time::{Instant, timeout_at};

use crate::dns::records::{absolute_data, failed};
use crate::dns::{Authority, BoundZone, Name, Observation, RData, RecordSet, RecordType, Visibility, absolute};
use crate::errors::VendorsError;

// --- [EVIDENCE] ------------------------------------------------------------------------

#[derive(Debug, Serialize)]
pub enum Answer {
    Exact { ttl: u32, values: BTreeSet<RData> },
    Proxied(BTreeSet<IpAddr>),
    Absent { code: ResponseCode, negative_ttl: Option<u32> },
    WrongAuthority,
    Different(BTreeSet<RData>),
    NonAuthoritative(ResponseCode),
    Unavailable(String),
}

#[derive(Debug, Serialize)]
pub struct AuthorityEvidence {
    pub server: Name,
    pub answers: BTreeMap<IpAddr, Answer>,
    pub unavailable: Option<String>,
}

#[derive(Debug, Serialize)]
pub struct Propagation {
    pub delegated: Result<BTreeSet<Name>, String>,
    pub authorities: Vec<AuthorityEvidence>,
}

impl Propagation {
    #[must_use]
    pub fn ready(&self) -> bool { self.reached(|answer| matches!(answer, Answer::Exact { .. } | Answer::Proxied(_))) }

    #[must_use]
    pub fn withdrawn(&self) -> bool { self.reached(|answer| matches!(answer, Answer::Absent { .. })) }

    #[must_use]
    pub fn contains(&self, values: &BTreeSet<RData>) -> bool {
        self.reached(|answer| match answer {
            Answer::Exact { values: found, .. } | Answer::Different(found) => values.is_subset(found),
            _ => false,
        })
    }

    fn reached(&self, predicate: impl Fn(&Answer) -> bool) -> bool {
        self.delegated.as_ref().is_ok_and(|delegated| {
            delegated.len() == self.authorities.len()
                && !self.authorities.is_empty()
                && self.authorities.iter().all(|authority| {
                    delegated.contains(&authority.server)
                        && authority.answers.values().any(&predicate)
                        && authority.answers.values().all(|answer| matches!(answer, Answer::Unavailable(_)) || predicate(answer))
                })
        })
    }
}

// --- [OBSERVATION] ----------------------------------------------------------------------

pub async fn propagation(zone: &Observation, records: &RecordSet, limit: Duration) -> Result<Propagation, VendorsError> { observe(zone, records, true, limit).await }

pub async fn withdrawal(zone: &Observation, records: &RecordSet, limit: Duration) -> Result<Propagation, VendorsError> { observe(zone, records, false, limit).await }

impl BoundZone {
    pub async fn propagation(&self, records: &RecordSet, limit: Duration) -> Result<Propagation, VendorsError> { propagation(self.observation(), records, limit).await }

    pub async fn private_resolution(&self, resolver: SocketAddr, records: &RecordSet, limit: Duration) -> Result<Answer, VendorsError> {
        let zone = self.observation();
        let apex = absolute(&zone.domain).map_err(|source| failed("read the private DNS name", source))?;
        let key = records.key();
        apex.zone_of(&key.name).then_some(()).ok_or_else(|| VendorsError::OutsideZone(key.clone()))?;
        (zone.visibility == Some(Visibility::Private)).then_some(()).ok_or_else(|| failed("resolve a private DNS record", "the hosted zone is not private"))?;
        let query = Query::query(key.name.clone(), key.kind);
        let deadline = Instant::now() + limit;
        let response = timeout_at(deadline, exchange(resolver, query, true, deadline))
            .await
            .map_err(|source| failed("resolve a private DNS record", source))?
            .map_err(|source| failed("resolve a private DNS record", source))?;
        Ok(evidence(&apex, records, true, false, false, vec![response]))
    }
}

async fn observe(zone: &Observation, records: &RecordSet, published: bool, limit: Duration) -> Result<Propagation, VendorsError> {
    let read_name = |name| absolute(name).map_err(|source| failed("read an authoritative DNS name", source));
    let apex = read_name(&zone.domain)?;
    let key = records.key();
    apex.zone_of(&key.name).then_some(()).ok_or_else(|| VendorsError::OutsideZone(key.clone()))?;
    (zone.visibility != Some(Visibility::Private)).then_some(()).ok_or_else(|| failed("observe public DNS propagation", "the hosted zone is private"))?;
    let resolver = crate::http::resolver().map_err(|source| failed("open the system resolver", source))?;
    let names = zone.name_servers.iter().map(|name| read_name(name)).collect::<Result<BTreeSet<_>, _>>()?;
    let deadline = Instant::now() + limit;
    let (delegated, glue) = match delegation(resolver, &apex, deadline).await {
        Ok((delegated, glue)) => (Ok(delegated), glue),
        Err(reason) => (Err(reason), HashMap::new()),
    };
    let synthesized = key.kind == RecordType::CNAME && (records.is_proxied() || key.name == apex && matches!(zone.authority, Authority::Cloudflare { .. }));
    let concurrent = resolver.options().num_concurrent_reqs.max(1);
    let authorities = stream::iter(names.into_iter().map(|server| {
        let addresses = glue.get(&server);
        sample(resolver, server, addresses, &apex, records, (published, synthesized), deadline)
    }))
    .buffered(concurrent)
    .collect()
    .await;
    Ok(Propagation { delegated, authorities })
}

async fn delegation(resolver: &TokioResolver, apex: &Name, deadline: Instant) -> Result<(BTreeSet<Name>, HashMap<Name, BTreeSet<IpAddr>>), String> {
    let mut parent = apex.base_name();
    let names = loop {
        match timeout_at(deadline, resolver.ns_lookup(parent.clone())).await.map_err(|error| error.to_string())? {
            Ok(response) => {
                let names = response
                    .answers()
                    .iter()
                    .filter_map(|record| match &record.data {
                        RData::NS(server) if record.name == parent => Some(server.0.clone()),
                        _ => None,
                    })
                    .collect::<BTreeSet<_>>();
                if !names.is_empty() {
                    break names;
                }
                if parent.is_root() {
                    return Err("no authoritative parent nameservers were reported".to_owned());
                }
            }
            Err(NetError::Dns(DnsError::NoRecordsFound(_))) if !parent.is_root() => {}
            Err(error) => return Err(error.to_string()),
        }
        parent = parent.base_name();
    };
    let addresses = join_all(names.into_iter().map(|name| timeout_at(deadline, resolver.lookup_ip(name))))
        .await
        .into_iter()
        .filter_map(|result| result.ok()?.ok())
        .flat_map(|answer| answer.iter().collect::<Vec<_>>())
        .collect::<BTreeSet<_>>();
    let responses = join_all(addresses.into_iter().map(|ip| timeout_at(deadline, exchange(SocketAddr::new(ip, 53), Query::query(apex.clone(), RecordType::NS), false, deadline)))).await;
    let referrals = responses
        .into_iter()
        .filter_map(|result| result.ok()?.ok())
        .filter_map(|response| {
            let records = response
                .authorities
                .iter()
                .chain(response.metadata.authoritative.then_some(&response.answers).into_iter().flatten())
                .filter_map(|record| match &record.data {
                    RData::NS(server) if &record.name == apex => Some(server.0.clone()),
                    _ => None,
                })
                .collect::<BTreeSet<_>>();
            match (response.metadata.response_code, records.is_empty()) {
                (ResponseCode::NoError, false) => Some((records, response.into_message().additionals)),
                (ResponseCode::NoError | ResponseCode::NXDomain, true)
                    if response.metadata.authoritative && response.authorities.iter().any(|record| record.name == parent && record.record_type() == RecordType::SOA) =>
                    Some((records, Vec::new())),
                _ => None,
            }
        })
        .collect::<Vec<_>>();
    let (delegation, _) = referrals.first().ok_or_else(|| format!("the authoritative servers for {parent} returned no delegation evidence for {apex}"))?;
    let agrees = referrals.iter().all(|(observed, _)| observed == delegation);
    let () = agrees.then_some(()).ok_or_else(|| format!("the authoritative servers for {parent} disagree about the delegation of {apex}"))?;
    let authorities = delegation.clone();
    let glue = referrals
        .into_iter()
        .flat_map(|(_, records)| records)
        .filter_map(|record| (authorities.contains(&record.name) && apex.zone_of(&record.name)).then(|| record.data.ip_addr().map(|ip| (record.name, ip))).flatten())
        .into_grouping_map()
        .collect::<BTreeSet<_>>();
    Ok((authorities, glue))
}

async fn sample(resolver: &TokioResolver, server: Name, glue: Option<&BTreeSet<IpAddr>>, apex: &Name, records: &RecordSet, scope: (bool, bool), deadline: Instant) -> AuthorityEvidence {
    let destinations = match glue {
        Some(addresses) => Ok(addresses.clone()),
        None => timeout_at(deadline, resolver.lookup_ip(server.clone()))
            .await
            .map_err(|source| source.to_string())
            .and_then(|result| result.map(|addresses| addresses.iter().collect()).map_err(|source| source.to_string())),
    };
    match destinations {
        Ok(addresses) => {
            let concurrent = resolver.options().num_concurrent_reqs.max(1);
            let answers = stream::iter(addresses.into_iter().map(async |ip| (ip, query(ip, apex, records, scope, deadline).await))).buffered(concurrent).collect::<Vec<_>>().await;
            AuthorityEvidence { server, answers: answers.into_iter().collect(), unavailable: None }
        }
        Err(source) => AuthorityEvidence { server, answers: BTreeMap::new(), unavailable: Some(source) },
    }
}

async fn query(ip: IpAddr, apex: &Name, records: &RecordSet, (published, synthesized): (bool, bool), deadline: Instant) -> Answer {
    let key = records.key();
    let address = SocketAddr::new(ip, 53);
    let query = |kind| exchange(address, Query::query(key.name.clone(), kind), false, deadline);
    let result = timeout_at(deadline, async {
        let kinds = match (synthesized, published) {
            (true, true) => &[RecordType::A, RecordType::AAAA][..],
            (true, false) => &[RecordType::A, RecordType::AAAA, RecordType::CNAME],
            (false, _) => core::slice::from_ref(&key.kind),
        };
        let replies = join_all(kinds.iter().copied().map(query)).await.into_iter().collect::<Result<Vec<_>, _>>()?;
        Ok::<_, NetError>(evidence(apex, records, published, synthesized || records.is_proxied(), true, replies))
    })
    .await;
    match result {
        Ok(Ok(answer)) => answer,
        Ok(Err(source)) => Answer::Unavailable(source.to_string()),
        Err(source) => Answer::Unavailable(source.to_string()),
    }
}

fn evidence(apex: &Name, records: &RecordSet, published: bool, synthesized: bool, require_authority: bool, responses: Vec<DnsResponse>) -> Answer {
    let declined = responses.iter().find_map(|answer| {
        let code = answer.metadata.response_code;
        (require_authority && !answer.metadata.authoritative || !matches!(code, ResponseCode::NoError | ResponseCode::NXDomain)).then_some(code)
    });
    match declined {
        Some(code) => Answer::NonAuthoritative(code),
        None => {
            let negative = responses.iter().all(|response| response.authorities.iter().any(|record| &record.name == apex && record.record_type() == RecordType::SOA));
            let code = if responses.iter().all(|response| response.metadata.response_code == ResponseCode::NXDomain) { ResponseCode::NXDomain } else { ResponseCode::NoError };
            let negative_ttl = responses.iter().filter_map(DnsResponse::negative_ttl).max();
            let key = records.key();
            let answer = responses
                .into_iter()
                .flat_map(|response| {
                    let kind = response.queries.first().map(Query::query_type);
                    response.into_message().answers.into_iter().filter(move |answer| answer.name == key.name && (Some(answer.record_type()) == kind || answer.record_type() == RecordType::CNAME))
                })
                .collect::<Vec<_>>();
            let ttl = answer.iter().map(|answer| answer.ttl).min().unwrap_or_default();
            let values = match answer.into_iter().map(|answer| absolute_data(answer.data)).collect::<Result<BTreeSet<_>, _>>() {
                Ok(values) => values,
                Err(error) => return Answer::Unavailable(error.to_string()),
            };
            let ips = (published && synthesized).then(|| values.iter().filter_map(RData::ip_addr).collect::<BTreeSet<_>>());
            match (published, ips) {
                (_, _) if values.is_empty() && negative => Answer::Absent { code, negative_ttl },
                (_, _) if values.is_empty() => Answer::WrongAuthority,
                (true, Some(ips)) if !ips.is_empty() && ips.len() == values.len() => Answer::Proxied(ips),
                (true, None) if values == *records.values() => Answer::Exact { ttl, values },
                _ => Answer::Different(values),
            }
        }
    }
}

async fn exchange(address: SocketAddr, query: Query, recursive: bool, deadline: Instant) -> Result<DnsResponse, NetError> {
    let runtime = TokioRuntimeProvider::default();
    let mut options = DnsRequestOptions::default();
    options.recursion_desired = recursive;
    let remaining = deadline.saturating_duration_since(Instant::now());
    let (client, background) = Client::from_sender(UdpClientStream::builder(address, runtime.clone()).with_timeout(Some(remaining)).build());
    let answer = response(client, background, query.clone(), options).await?;
    if answer.metadata.truncation {
        let tcp_budget = deadline.saturating_duration_since(Instant::now());
        let (stream, sender) = TcpClientStream::new(address, None, Some(tcp_budget), runtime);
        let (stream_client, reader) = Client::with_timeout(stream.await?, sender, tcp_budget);
        response(stream_client, reader, query, options).await
    } else {
        Ok(answer)
    }
}

async fn response(client: Client<TokioRuntimeProvider>, background: impl Future<Output = ()>, query: Query, options: DnsRequestOptions) -> Result<DnsResponse, NetError> {
    let mut replies = client.lookup(query, options);
    match select(pin!(replies.next()), pin!(background)).await {
        Either::Left((message, _)) => message.unwrap_or(Err(NetError::ConnectionClosed)),
        Either::Right(((), _)) => Err(NetError::ConnectionClosed),
    }
}
