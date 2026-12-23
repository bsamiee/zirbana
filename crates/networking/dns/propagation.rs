use core::net::{IpAddr, SocketAddr};
use core::time::Duration;
use std::collections::{BTreeMap, BTreeSet, HashMap};

use futures::future::join_all;
use futures::{StreamExt, stream};
use hickory_resolver::TokioResolver;
use hickory_resolver::net::NetError;
use hickory_resolver::proto::op::{DnsResponse, Query, ResponseCode};
use hickory_resolver::proto::rr::{Name, RData, RecordType};
use serde::Serialize;
use tokio::time::{Instant, timeout_at};

use crate::delegation::{delegation, exchange, resolver};
use crate::errors::DnsError;
use crate::records::{RecordSet, absolute, absolute_data};
use crate::zones::{Visibility, Zone, ZoneClient, ZoneIdentity};

// --- [TYPES] ---------------------------------------------------------------------------

#[derive(Debug, Serialize)]
pub enum Answer {
    Exact { ttl: u32, values: BTreeSet<RData> },
    Proxied(BTreeSet<IpAddr>),
    Absent { code: ResponseCode, negative_ttl: Option<u32> },
    Lame,
    Different(BTreeSet<RData>),
    NonAuthoritative(ResponseCode),
    Unavailable(String),
}

#[derive(Debug, Serialize)]
pub struct NameServerAnswers {
    pub server: Name,
    pub answers: BTreeMap<IpAddr, Answer>,
    pub unavailable: Option<String>,
}

#[derive(Debug, Serialize)]
pub struct Propagation {
    pub delegated: Result<BTreeSet<Name>, String>,
    pub name_servers: Vec<NameServerAnswers>,
}

impl Propagation {
    #[must_use]
    pub fn is_published(&self) -> bool { self.reached(|answer| matches!(answer, Answer::Exact { .. } | Answer::Proxied(_))) }

    #[must_use]
    pub fn is_withdrawn(&self) -> bool { self.reached(|answer| matches!(answer, Answer::Absent { .. })) }

    #[must_use]
    pub fn contains(&self, values: &BTreeSet<RData>) -> bool {
        self.reached(|answer| match answer {
            Answer::Exact { values: found, .. } | Answer::Different(found) => values.is_subset(found),
            _ => false,
        })
    }

    fn reached(&self, predicate: impl Fn(&Answer) -> bool) -> bool {
        self.delegated.as_ref().is_ok_and(|delegated| {
            delegated.len() == self.name_servers.len()
                && !self.name_servers.is_empty()
                && self.name_servers.iter().all(|answered| {
                    delegated.contains(&answered.server)
                        && answered.answers.values().any(&predicate)
                        && answered.answers.values().all(|answer| matches!(answer, Answer::Unavailable(_)) || predicate(answer))
                })
        })
    }
}

// --- [OPERATIONS] ----------------------------------------------------------------------

pub async fn propagation(zone: &Zone, records: &RecordSet, limit: Duration) -> Result<Propagation, DnsError> { observe(zone, records, true, limit).await }

pub async fn withdrawal(zone: &Zone, records: &RecordSet, limit: Duration) -> Result<Propagation, DnsError> { observe(zone, records, false, limit).await }

impl ZoneClient {
    pub async fn private_resolution(&self, resolver: SocketAddr, records: &RecordSet, limit: Duration) -> Result<Answer, DnsError> {
        let zone = self.zone();
        let apex = zone.apex()?;
        let key = records.key();
        apex.zone_of(&key.name).ok_or_else(|| DnsError::OutsideZone(key.clone()))?;
        let unresolved = "resolve a private DNS record";
        (zone.visibility == Some(Visibility::Private)).ok_or_else(|| DnsError::protocol(unresolved)("the zone is public"))?;
        let deadline = Instant::now() + limit;
        let query = Query::query(key.name.clone(), key.kind);
        let response = timeout_at(deadline, exchange(resolver, query, true, deadline)).await.map_err(DnsError::protocol(unresolved))?.map_err(DnsError::protocol(unresolved))?;
        Ok(answer(&apex, records, true, false, false, vec![response]))
    }
}

async fn observe(zone: &Zone, records: &RecordSet, published: bool, limit: Duration) -> Result<Propagation, DnsError> {
    let read_name = |name| absolute(name).map_err(DnsError::protocol("read an authoritative DNS name"));
    let apex = zone.apex()?;
    let key = records.key();
    apex.zone_of(&key.name).ok_or_else(|| DnsError::OutsideZone(key.clone()))?;
    (zone.visibility != Some(Visibility::Private)).ok_or_else(|| DnsError::protocol("observe public DNS propagation")("the zone is private"))?;
    let resolver = resolver()?;
    let names = zone.name_servers.iter().map(|name| read_name(name)).collect::<Result<BTreeSet<_>, _>>()?;
    let deadline = Instant::now() + limit;
    let (delegated, glue) = match delegation(resolver, &apex, deadline).await {
        Ok((delegated, glue)) => (Ok(delegated), glue),
        Err(reason) => (Err(reason), HashMap::new()),
    };
    let synthesized = key.kind == RecordType::CNAME && (records.is_proxied() || key.name == apex && matches!(zone.identity, ZoneIdentity::Cloudflare { .. }));
    let concurrent = resolver.options().num_concurrent_reqs.max(1);
    let name_servers = stream::iter(names.into_iter().map(|server| {
        let addresses = glue.get(&server);
        sample(resolver, server, addresses, &apex, records, (published, synthesized), deadline)
    }))
    .buffered(concurrent)
    .collect()
    .await;
    Ok(Propagation { delegated, name_servers })
}

async fn sample(resolver: &TokioResolver, server: Name, glue: Option<&BTreeSet<IpAddr>>, apex: &Name, records: &RecordSet, scope: (bool, bool), deadline: Instant) -> NameServerAnswers {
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
            NameServerAnswers { server, answers: answers.into_iter().collect(), unavailable: None }
        }
        Err(source) => NameServerAnswers { server, answers: BTreeMap::new(), unavailable: Some(source) },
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
        Ok::<_, NetError>(answer(apex, records, published, synthesized || records.is_proxied(), true, replies))
    })
    .await;
    match result {
        Ok(Ok(answer)) => answer,
        Ok(Err(source)) => Answer::Unavailable(source.to_string()),
        Err(source) => Answer::Unavailable(source.to_string()),
    }
}

fn answer(apex: &Name, records: &RecordSet, published: bool, synthesized: bool, require_authority: bool, responses: Vec<DnsResponse>) -> Answer {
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
            let records_found = responses
                .into_iter()
                .flat_map(|response| {
                    let kind = response.queries.first().map(Query::query_type);
                    response.into_message().answers.into_iter().filter(move |answer| answer.name == key.name && (Some(answer.record_type()) == kind || answer.record_type() == RecordType::CNAME))
                })
                .collect::<Vec<_>>();
            let ttl = records_found.iter().map(|record| record.ttl).min().unwrap_or_default();
            let values = match records_found.into_iter().map(|record| absolute_data(record.data)).collect::<Result<BTreeSet<_>, _>>() {
                Ok(values) => values,
                Err(error) => return Answer::Unavailable(error.to_string()),
            };
            let ips = (published && synthesized).then(|| values.iter().filter_map(RData::ip_addr).collect::<BTreeSet<_>>());
            match (published, ips) {
                (_, _) if values.is_empty() && negative => Answer::Absent { code, negative_ttl },
                (_, _) if values.is_empty() => Answer::Lame,
                (true, Some(ips)) if !ips.is_empty() && ips.len() == values.len() => Answer::Proxied(ips),
                (true, None) if values == *records.values() => Answer::Exact { ttl, values },
                _ => Answer::Different(values),
            }
        }
    }
}
