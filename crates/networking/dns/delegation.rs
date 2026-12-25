use core::iter;
use core::net::{IpAddr, SocketAddr};
use core::time::Duration;
use std::collections::{BTreeMap, BTreeSet};
use std::pin::pin;

use futures::{StreamExt, stream};
use hickory_resolver::TokioResolver;
use hickory_resolver::config::ResolveHosts;
use hickory_resolver::net::NetError;
use hickory_resolver::net::runtime::TokioRuntimeProvider;
use hickory_resolver::net::tcp::TcpClientStream;
use hickory_resolver::net::udp::UdpClientStream;
use hickory_resolver::net::xfer::{DnsHandle, DnsRequestSender, FirstAnswer};
use hickory_resolver::proto::op::{DnsRequest, DnsRequestOptions, DnsResponse, Query, ResponseCode};
use hickory_resolver::proto::rr::rdata::NS;
use hickory_resolver::proto::rr::{Name, RData, Record, RecordType};
use itertools::Itertools;

use crate::errors::DnsError;

// --- [OPERATIONS] ----------------------------------------------------------------------

// --- [NAME_SERVERS]

pub fn resolver() -> Result<TokioResolver, DnsError> {
    TokioResolver::builder_tokio()
        .and_then(|mut builder| {
            builder.options_mut().use_hosts_file = ResolveHosts::Never;
            builder.build()
        })
        .map_err(DnsError::protocol("open the system resolver"))
}

pub(crate) async fn name_servers(apex: &Name) -> Result<Vec<String>, DnsError> {
    let response = resolver()?.ns_lookup(apex.clone()).await.map_err(DnsError::protocol(format_args!("resolve the name servers of {apex}")))?;
    Ok(servers(response.answers(), apex).iter().map(Name::to_ascii).collect())
}

fn servers<'record>(records: impl IntoIterator<Item = &'record Record>, owner: &Name) -> BTreeSet<Name> {
    let server = |record: &Record| match &record.data {
        RData::NS(NS(server)) if record.name == *owner => Some(server.to_lowercase()),
        _ => None,
    };
    records.into_iter().filter_map(server).collect()
}

pub(crate) async fn addresses(resolver: &TokioResolver, server: &Name) -> Result<BTreeSet<IpAddr>, String> {
    match resolver.lookup_ip(server.clone()).await {
        Err(error) if error.is_no_records_found() => Ok(BTreeSet::new()),
        found => found.map(|found| found.iter().collect()).map_err(|error| error.to_string()),
    }
}

// --- [DELEGATION]

pub(crate) async fn delegation(resolver: &TokioResolver, apex: &Name) -> Result<BTreeMap<Name, Result<BTreeSet<IpAddr>, String>>, String> {
    let ancestors = iter::successors(Some(apex.base_name()), |name| (!name.is_root()).then(|| name.base_name()));
    let zones = stream::iter(ancestors).filter_map(async |name| match resolver.ns_lookup(name.clone()).await {
        Ok(found) => Some(servers(found.answers(), &name)).filter(|names| !names.is_empty()).map(|names| Ok((name, names))),
        Err(error) if error.is_no_records_found() => None,
        Err(error) => Some(Err(format!("the name servers of {name} are unknown: {error}"))),
    });
    let (parent, names) = pin!(zones).next().await.ok_or_else(|| format!("no parent zone of {apex} has name servers"))??;
    let concurrent = resolver.options().max_active_requests;
    let asked = stream::iter(names).map(async |server| referral(resolver, &parent, apex, &server).await.map_err(|reason| format!("{server}: {reason}")));
    let (referrals, silent): (Vec<_>, Vec<_>) = asked.buffered(concurrent).collect::<Vec<_>>().await.into_iter().partition_result();
    (!referrals.is_empty()).ok_or_else(|| format!("no name server of {parent} states the delegation of {apex} ({})", silent.iter().format("; ")))?;
    let delegated = referrals.iter().flat_map(|(stated, _)| stated).cloned().collect::<BTreeSet<_>>();
    let is_partial = !delegated.is_empty() && referrals.iter().any(|(stated, _)| stated.is_empty());
    (!is_partial).ok_or_else(|| format!("some name servers of {parent} delegate {apex} to {} and others do not delegate it", delegated.iter().format(", ")))?;
    let additionals = referrals.into_iter().flat_map(|(_, additionals)| additionals).filter(|record| apex.zone_of(&record.name));
    let glue = additionals.filter_map(|record| Some((record.data.ip_addr()?, record.name))).map(|(ip, name)| (name, ip)).into_grouping_map().collect::<BTreeSet<_>>();
    let addressed = stream::iter(delegated).map(async |server| {
        let known = match glue.get(&server) {
            Some(known) => Ok(known.clone()),
            None => addresses(resolver, &server).await,
        };
        (server, known)
    });
    Ok(addressed.buffered(concurrent).collect().await)
}

async fn referral(resolver: &TokioResolver, parent: &Name, apex: &Name, server: &Name) -> Result<(BTreeSet<Name>, Vec<Record>), String> {
    let mut last = Err("it has no address".to_owned());
    for ip in addresses(resolver, server).await? {
        let reply = exchange(resolver.options().timeout, SocketAddr::new(ip, 53), Query::query(apex.clone(), RecordType::NS), false).await;
        last = reply.map_err(|error| error.to_string()).and_then(|reply| stated(parent, apex, reply));
        if last.is_ok() {
            break;
        }
    }
    last
}

fn stated(parent: &Name, apex: &Name, reply: DnsResponse) -> Result<(BTreeSet<Name>, Vec<Record>), String> {
    let message = reply.into_message();
    let is_authoritative = message.metadata.authoritative;
    let servers = servers(message.authorities.iter().chain(message.answers.iter().filter(|_| is_authoritative)), apex);
    let is_denied = is_authoritative && message.authorities.iter().any(|record| record.name == *parent && record.record_type() == RecordType::SOA);
    let is_alias = is_authoritative && message.answers.iter().any(|record| record.name == *apex && record.record_type() == RecordType::CNAME);
    match message.metadata.response_code {
        _ if message.metadata.truncation => Err("its answer is cut short, and TCP gives no other".to_owned()),
        ResponseCode::NoError | ResponseCode::NXDomain if !servers.is_empty() || is_denied || is_alias => Ok((servers, message.additionals)),
        code => Err(format!("{code} without a delegation")),
    }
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
