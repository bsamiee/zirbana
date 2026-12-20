use std::collections::{BTreeMap, BTreeSet};
use std::net::{IpAddr, SocketAddr};
use std::pin::pin;
use std::time::Duration;

use futures::StreamExt;
use futures::future::{Either, join_all, select};
use hickory_resolver::TokioResolver;
use hickory_resolver::net::client::Client;
use hickory_resolver::net::runtime::TokioRuntimeProvider;
use hickory_resolver::net::tcp::TcpClientStream;
use hickory_resolver::net::udp::UdpClientStream;
use hickory_resolver::net::{DnsHandle, NetError};
use hickory_resolver::proto::op::{DnsRequestOptions, DnsResponse, Query, ResponseCode};
use serde::Serialize;
use tokio::time::timeout;

use crate::dns::records::failed;
use crate::dns::{Authority, BoundZone, Name, Observation, RData, RecordError, RecordSet, RecordType, Visibility, absolute};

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
    pub fn ready(&self) -> bool { self.reached(|answer| matches!(answer, Answer::Exact { .. } | Answer::Proxied(_))) }

    pub fn withdrawn(&self) -> bool { self.reached(|answer| matches!(answer, Answer::Absent { .. })) }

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

pub async fn propagation(zone: &Observation, records: &RecordSet, limit: Duration) -> Result<Propagation, RecordError> { observe(zone, records, true, limit).await }

pub async fn withdrawal(zone: &Observation, records: &RecordSet, limit: Duration) -> Result<Propagation, RecordError> { observe(zone, records, false, limit).await }

impl BoundZone<'_> {
    pub async fn propagation(&self, records: &RecordSet, limit: Duration) -> Result<Propagation, RecordError> {
        propagation(self.observation(), records, limit).await
    }

    pub async fn private_resolution(&self, resolver: SocketAddr, records: &RecordSet, limit: Duration) -> Result<Answer, RecordError> {
        let zone = self.observation();
        let apex = absolute(&zone.domain).map_err(|source| failed("read the private DNS name", source))?;
        let key = records.key();
        apex.zone_of(&key.name).then_some(()).ok_or_else(|| RecordError::OutsideZone(key.clone()))?;
        (zone.visibility == Some(Visibility::Private)).then_some(()).ok_or_else(|| failed("resolve a private DNS record", "the hosted zone is not private"))?;
        let query = Query::query(key.name.clone(), key.kind);
        let response = timeout(limit, exchange(resolver, query, true, limit)).await.map_err(|source| failed("resolve a private DNS record", source))?
            .map_err(|source| failed("resolve a private DNS record", source))?;
        Ok(evidence(&apex, records, true, false, false, vec![response]))
    }
}

async fn observe(zone: &Observation, records: &RecordSet, published: bool, limit: Duration) -> Result<Propagation, RecordError> {
    let read_name = |name| absolute(name).map_err(|source| failed("read an authoritative DNS name", source));
    let apex = read_name(&zone.domain)?;
    let key = records.key();
    apex.zone_of(&key.name).then_some(()).ok_or_else(|| RecordError::OutsideZone(key.clone()))?;
    (zone.visibility != Some(Visibility::Private)).then_some(()).ok_or_else(|| failed("observe public DNS propagation", "the hosted zone is private"))?;
    let resolver = TokioResolver::builder_tokio().map_err(|source| failed("read resolver configuration", source))?.build().map_err(|source| failed("open the system resolver", source))?;
    let names = zone.name_servers.iter().map(|name| read_name(name)).collect::<Result<BTreeSet<_>, _>>()?;
    let delegated = async {
        timeout(limit, resolver.ns_lookup(apex.clone()))
            .await
            .map_err(|source| source.to_string())?
            .map(|response| {
                response
                    .answers()
                    .iter()
                    .filter_map(|answer| match &answer.data {
                        RData::NS(server) if answer.name == apex => Some(server.0.clone()),
                        _ => None,
                    })
                    .collect()
            })
            .map_err(|source| source.to_string())
    };
    let synthesized = key.kind == RecordType::CNAME && (records.is_proxied() || key.name == apex && matches!(zone.authority, Authority::Cloudflare { .. }));
    let authorities = join_all(names.into_iter().map(|server| sample(&resolver, server, &apex, records, (published, synthesized), limit)));
    let (delegated, authorities) = futures::join!(delegated, authorities);
    Ok(Propagation { delegated, authorities })
}

async fn sample(resolver: &TokioResolver, server: Name, apex: &Name, records: &RecordSet, scope: (bool, bool), limit: Duration) -> AuthorityEvidence {
    let resolved = timeout(limit, resolver.lookup_ip(server.clone())).await.map_err(|source| source.to_string()).and_then(|result| result.map_err(|source| source.to_string()));
    match resolved {
        Ok(addresses) => {
            let answers = join_all(addresses.iter().collect::<BTreeSet<_>>().into_iter().map(async |ip| (ip, query(ip, apex, records, scope, limit).await))).await;
            AuthorityEvidence { server, answers: answers.into_iter().collect(), unavailable: None }
        }
        Err(source) => AuthorityEvidence { server, answers: BTreeMap::new(), unavailable: Some(source) },
    }
}

async fn query(ip: IpAddr, apex: &Name, records: &RecordSet, (published, synthesized): (bool, bool), limit: Duration) -> Answer {
    let key = records.key();
    let address = SocketAddr::new(ip, 53);
    let query = |kind| exchange(address, Query::query(key.name.clone(), kind), false, limit);
    let result = timeout(limit, async {
        let kinds = match (synthesized, published) {
            (true, true) => &[RecordType::A, RecordType::AAAA][..],
            (true, false) => &[RecordType::A, RecordType::AAAA, RecordType::CNAME],
            (false, _) => std::slice::from_ref(&key.kind),
        };
        let replies = futures::future::try_join_all(kinds.iter().copied().map(query)).await?;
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
            let negative = responses.iter().all(|response| {
                response.authorities.iter().any(|record| &record.name == apex && record.record_type() == RecordType::SOA)
            });
            let code = match responses.iter().all(|response| response.metadata.response_code == ResponseCode::NXDomain) {
                true => ResponseCode::NXDomain,
                false => ResponseCode::NoError,
            };
            let negative_ttl = responses.iter().filter_map(DnsResponse::negative_ttl).max();
            let key = records.key();
            let answer = responses
                .into_iter()
                .flat_map(|response| {
                    let kind = response.queries.first().map(Query::query_type);
                    response.into_message().answers.into_iter().filter(move |answer| answer.name == key.name && Some(answer.record_type()) == kind)
                })
                .collect::<Vec<_>>();
            let ttl = answer.iter().map(|answer| answer.ttl).min().unwrap_or_default();
            let values: BTreeSet<_> = answer.into_iter().map(|answer| answer.data).collect();
            match (published, synthesized) {
                (_, _) if values.is_empty() && negative => Answer::Absent { code, negative_ttl },
                (_, _) if values.is_empty() => Answer::WrongAuthority,
                (true, true) if !values.is_empty() => Answer::Proxied(values.iter().filter_map(RData::ip_addr).collect()),
                (true, false) if values == *records.values() => Answer::Exact { ttl, values },
                _ => Answer::Different(values),
            }
        }
    }
}

async fn exchange(address: SocketAddr, query: Query, recursive: bool, limit: Duration) -> Result<DnsResponse, NetError> {
    let runtime = TokioRuntimeProvider::default();
    let mut options = DnsRequestOptions::default();
    options.recursion_desired = recursive;
    let (client, background) = Client::from_sender(UdpClientStream::builder(address, runtime.clone()).with_timeout(Some(limit)).build());
    let answer = response(client, background, query.clone(), options).await?;
    match answer.metadata.truncation {
        false => Ok(answer),
        true => {
            let (stream, sender) = TcpClientStream::new(address, None, Some(limit), runtime);
            let (client, background) = Client::with_timeout(stream.await?, sender, limit);
            response(client, background, query, options).await
        }
    }
}

async fn response(client: Client<TokioRuntimeProvider>, background: impl Future<Output = ()>, query: Query, options: DnsRequestOptions) -> Result<DnsResponse, NetError> {
    let mut replies = client.lookup(query, options);
    match select(pin!(replies.next()), pin!(background)).await {
        Either::Left((message, _)) => message.unwrap_or(Err(NetError::ConnectionClosed)),
        Either::Right(((), _)) => Err(NetError::ConnectionClosed),
    }
}
