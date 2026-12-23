use core::net::{IpAddr, SocketAddr};
use std::collections::{BTreeSet, HashMap};
use std::pin::pin;
use std::sync::OnceLock;

use futures::StreamExt;
use futures::future::{Either, join_all, select};
use hickory_resolver::TokioResolver;
use hickory_resolver::net::client::Client;
use hickory_resolver::net::runtime::TokioRuntimeProvider;
use hickory_resolver::net::tcp::TcpClientStream;
use hickory_resolver::net::udp::UdpClientStream;
use hickory_resolver::net::{self, DnsHandle, NetError};
use hickory_resolver::proto::op::{DnsRequestOptions, DnsResponse, Query, ResponseCode};
use hickory_resolver::proto::rr::{Name, RData, RecordType};
use itertools::Itertools;
use tokio::time::{Instant, timeout_at};

use crate::errors::DnsError;

// --- [OPERATIONS] ----------------------------------------------------------------------

// --- [NAME_SERVERS]

pub(crate) async fn name_servers(apex: &Name) -> Result<Vec<String>, DnsError> {
    let response = resolver()?.ns_lookup(apex.clone()).await.map_err(DnsError::protocol("resolve NS records"))?;
    Ok(response
        .answers()
        .iter()
        .filter_map(|record| match &record.data {
            RData::NS(server) if record.name == *apex => Some(server.0.to_ascii()),
            _ => None,
        })
        .collect())
}

pub(crate) async fn delegation(resolver: &TokioResolver, apex: &Name, deadline: Instant) -> Result<(BTreeSet<Name>, HashMap<Name, BTreeSet<IpAddr>>), String> {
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
            Err(NetError::Dns(net::DnsError::NoRecordsFound(_))) if !parent.is_root() => {}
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

// --- [EXCHANGES]

pub(crate) fn resolver() -> Result<&'static TokioResolver, DnsError> {
    static RESOLVER: OnceLock<TokioResolver> = OnceLock::new();
    RESOLVER.get_or_try_init(|| TokioResolver::builder_tokio()?.build()).map_err(DnsError::protocol("open the system resolver"))
}

pub(crate) async fn exchange(address: SocketAddr, query: Query, recursive: bool, deadline: Instant) -> Result<DnsResponse, NetError> {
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
