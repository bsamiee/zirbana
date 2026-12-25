use core::iter;
use core::net::{IpAddr, SocketAddr};
use core::time::Duration;
use std::collections::{BTreeSet, HashMap};
use std::pin::pin;

use futures::{StreamExt, TryStreamExt, stream};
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

// --- [TYPES] ---------------------------------------------------------------------------

#[derive(Debug, Default)]
pub(crate) struct Delegation {
    pub servers: BTreeSet<Name>,
    pub glue: HashMap<Name, BTreeSet<IpAddr>>,
}

impl Delegation {
    pub(crate) async fn addresses(&self, resolver: &TokioResolver, server: &Name) -> Result<BTreeSet<IpAddr>, NetError> {
        match self.glue.get(server) {
            Some(known) => Ok(known.clone()),
            None => addresses(resolver, server).await,
        }
    }
}

// --- [OPERATIONS] ----------------------------------------------------------------------

// --- [NAME_SERVERS]

pub fn resolver() -> Result<TokioResolver, DnsError> {
    TokioResolver::builder_tokio()
        .and_then(|mut builder| {
            builder.options_mut().use_hosts_file = ResolveHosts::Never;
            builder.build()
        })
        .map_err(DnsError::exchange("open the system resolver"))
}

pub(crate) async fn name_servers(apex: &Name) -> Result<Vec<String>, DnsError> {
    let response = resolver()?.ns_lookup(apex.clone()).await.map_err(DnsError::exchange(format!("resolve the name servers of {apex}")))?;
    Ok(servers(response.answers(), apex).iter().map(Name::to_ascii).collect())
}

fn servers<'record>(records: impl IntoIterator<Item = &'record Record>, owner: &Name) -> BTreeSet<Name> {
    let server = |record: &Record| match &record.data {
        RData::NS(NS(server)) if record.name == *owner => Some(server.to_lowercase()),
        _ => None,
    };
    records.into_iter().filter_map(server).collect()
}

async fn addresses(resolver: &TokioResolver, server: &Name) -> Result<BTreeSet<IpAddr>, NetError> {
    match resolver.lookup_ip(server.clone()).await {
        Err(error) if error.is_no_records_found() => Ok(BTreeSet::new()),
        found => found.map(|found| found.iter().collect()),
    }
}

// --- [DELEGATION]

pub(crate) async fn delegation(resolver: &TokioResolver, apex: &Name) -> Result<Delegation, String> {
    let ancestors = iter::successors(Some(apex.base_name()), |name| (!name.is_root()).then(|| name.base_name()));
    let zones = stream::iter(ancestors).filter_map(async |name| match resolver.ns_lookup(name.clone()).await {
        Ok(found) => {
            let names = servers(found.answers(), &name);
            (!names.is_empty()).then_some(Ok((name, names)))
        }
        Err(error) if error.is_no_records_found() => None,
        Err(error) => Some(Err(format!("the name servers of {name} are unknown: {error}"))),
    });
    let (parent, names) = pin!(zones).next().await.ok_or_else(|| format!("no parent zone of {apex} has name servers"))??;
    let (referrals, silent): (Vec<_>, Vec<_>) = stream::iter(names)
        .map(async |server| referral(resolver, &parent, apex, &server).await.map_err(|reason| format!("{server}: {reason}")))
        .buffered(resolver.options().max_active_requests)
        .collect::<Vec<_>>()
        .await
        .into_iter()
        .partition_result();
    (!referrals.is_empty()).ok_or_else(|| format!("no name server of {parent} states the delegation of {apex} ({})", silent.iter().format("; ")))?;
    let servers = referrals.iter().flat_map(|(stated, _)| stated).cloned().collect::<BTreeSet<_>>();
    let is_partial = !servers.is_empty() && referrals.iter().any(|(stated, _)| stated.is_empty());
    (!is_partial).ok_or_else(|| format!("some name servers of {parent} delegate {apex} to {} and others do not delegate it", servers.iter().format(", ")))?;
    let glue = referrals
        .into_iter()
        .flat_map(|(_, additionals)| additionals)
        .filter(|record| servers.contains(&record.name) && apex.zone_of(&record.name))
        .filter_map(|record| record.data.ip_addr().map(|ip| (record.name, ip)))
        .into_grouping_map()
        .collect::<BTreeSet<_>>();
    Ok(Delegation { servers, glue })
}

async fn referral(resolver: &TokioResolver, parent: &Name, apex: &Name, server: &Name) -> Result<(BTreeSet<Name>, Vec<Record>), String> {
    let addresses = addresses(resolver, server).await.map_err(|error| error.to_string())?;
    let asked = stream::iter(addresses).map(Ok).try_fold("it has no address".to_owned(), async |_, ip| {
        let reply = exchange(resolver.options().timeout, SocketAddr::new(ip, 53), Query::query(apex.clone(), RecordType::NS), false).await;
        match reply.map_err(|error| error.to_string()).and_then(|reply| stated(parent, apex, reply)) {
            Ok(found) => Err(found),
            Err(reason) => Ok(reason),
        }
    });
    asked.await.map_or_else(Ok, Err)
}

fn stated(parent: &Name, apex: &Name, reply: DnsResponse) -> Result<(BTreeSet<Name>, Vec<Record>), String> {
    let message = reply.into_message();
    let is_authoritative = message.metadata.authoritative;
    let servers = servers(message.authorities.iter().chain(message.answers.iter().filter(|_| is_authoritative)), apex);
    let is_alias = || message.answers.iter().any(|record| record.name == *apex && record.record_type() == RecordType::CNAME);
    let is_denied = || message.authorities.iter().any(|record| record.name == *parent && record.record_type() == RecordType::SOA);
    match message.metadata.response_code {
        _ if message.metadata.truncation => Err("its answer is cut short, and TCP gives no other".to_owned()),
        ResponseCode::NoError if !servers.is_empty() => Ok((servers, message.additionals)),
        ResponseCode::NoError | ResponseCode::NXDomain if is_authoritative && servers.is_empty() && (is_denied() || is_alias()) => Ok((servers, Vec::new())),
        code => Err(format!("{code} without a delegation")),
    }
}

// --- [EXCHANGES]

pub(crate) async fn exchange(limit: Duration, address: SocketAddr, query: Query, is_recursive: bool) -> Result<DnsResponse, NetError> {
    let runtime = &TokioRuntimeProvider::default();
    let mut options = DnsRequestOptions::default();
    options.recursion_desired = is_recursive;
    let request = DnsRequest::from_query(query, options);
    let reply = UdpClientStream::builder(address, runtime.clone()).with_timeout(Some(limit)).build().send_message(request.clone()).first_answer().await?;
    if reply.metadata.truncation {
        let whole = async { TcpClientStream::exchange(address, None, limit, None, runtime.clone()).await?.send(request).first_answer().await };
        whole.await.or(Ok(reply))
    } else {
        Ok(reply)
    }
}
