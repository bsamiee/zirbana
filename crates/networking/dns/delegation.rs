use core::net::{IpAddr, SocketAddr};
use core::{fmt, future::ready, iter, pin::pin, time::Duration};
use std::collections::{BTreeMap, BTreeSet};

use futures::{StreamExt, TryStreamExt, future::join, stream};
use hickory_resolver::TokioResolver;
use hickory_resolver::proto::op::{DnsResponse, Query, ResponseCode};
use hickory_resolver::proto::rr::{Name, Record, RecordType};
use itertools::Itertools;
use serde::Serialize;

use crate::errors::DnsError;
use crate::name_servers::{Answer, NameServers, addresses, exchange, name_servers};
use crate::{records::presentation::PresentationFormat, zones::Zone};

// --- [TYPES] ---------------------------------------------------------------------------

// --- [REFERRALS]

#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct Referral {
    pub servers: BTreeSet<Name>,
    pub ttl: Option<u32>,
    pub glue: BTreeMap<Name, BTreeSet<IpAddr>>,
    pub glue_ttl: Option<u32>,
    pub serves_zone: bool,
}

impl Referral {
    fn parse(parent: &Name, apex: &Name, reply: &DnsResponse) -> Result<Self, String> {
        let is_authoritative = reply.metadata.authoritative;
        let is_referring = |record: &&Record| record.name == *apex && record.record_type() == RecordType::NS;
        let referring = reply.authorities.iter().chain(reply.answers.iter().filter(|_| is_authoritative)).filter(is_referring);
        let glue = reply.additionals.iter().filter(|record| apex.zone_of(&record.name)).filter_map(|record| Some((record, record.data.ip_addr()?)));
        let is_denied = is_authoritative && reply.authorities.iter().any(|record| record.name == *parent && record.record_type() == RecordType::SOA);
        let is_alias = is_authoritative && reply.answers.iter().any(|record| record.name == *apex && record.record_type() == RecordType::CNAME);
        match (reply.metadata.response_code, referring.clone().map(|record| record.ttl).max()) {
            _ if reply.metadata.truncation => Err("its answer is cut short, and TCP gives no other".to_owned()),
            (ResponseCode::NoError | ResponseCode::NXDomain, ttl) if ttl.is_some() || is_denied || is_alias => Ok(Self {
                servers: name_servers(referring, apex),
                ttl,
                glue: grouped(glue.clone().map(|(record, address)| (record.name.to_lowercase(), address))),
                glue_ttl: glue.map(|(record, _)| record.ttl).max(),
                serves_zone: is_authoritative && reply.answers.iter().any(|record| is_referring(&record)),
            }),
            (code, _) => Err(format!("{code} without a delegation")),
        }
    }
}

#[derive(Debug)]
pub(crate) struct Referrals {
    apex: Name,
    parent: Name,
    by_server: BTreeMap<Name, Result<Referral, String>>,
}

impl Referrals {
    pub(crate) async fn read(resolver: &TokioResolver, apex: &Name) -> Result<Self, DnsError> {
        let (parent, servers) = enclosing_zone(resolver, apex.base_name()).await?;
        let by_server = ask_each(resolver, servers, &Query::query(apex.clone(), RecordType::NS), |reply| Referral::parse(&parent, apex, reply)).await;
        by_server.values().any(Result::is_ok).ok_or_else(|| unanswered(apex, &by_server))?;
        Ok(Self { apex: apex.clone(), parent, by_server })
    }

    pub(crate) async fn servers(&self, resolver: &TokioResolver) -> Result<NameServers, DnsError> {
        let referrals = self.by_server.values().flatten();
        let is_partial = referrals.clone().map(|referral| referral.servers.is_empty()).unique().count() > 1;
        let undelegated = || DnsError::protocol(format_args!("read the delegation of {}", self.apex))(format!("some name servers of {} do not delegate it yet", self.parent));
        let is_unknown = referrals.clone().all(|referral| referral.servers.is_empty()) && self.by_server.values().any(Result::is_err);
        (!is_partial).ok_or_else(undelegated)?;
        (!is_unknown).ok_or_else(|| unanswered(&self.apex, &self.by_server))?;
        Ok(self.locate(resolver).await)
    }

    async fn locate(&self, resolver: &TokioResolver) -> NameServers {
        let referrals = self.by_server.values().flatten();
        let glue = referrals.clone().flat_map(|referral| &referral.glue).flat_map(|(server, addresses)| addresses.iter().map(move |address| (server.clone(), *address)));
        NameServers::locate(resolver, referrals.clone().flat_map(|referral| &referral.servers).cloned().collect(), &grouped(glue)).await
    }
}

// --- [DELEGATIONS]

#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct Delegation {
    pub apex: Name,
    pub parent: Name,
    pub referrals: BTreeMap<Name, Result<Referral, String>>,
    pub servers: NameServers,
    pub apex_ttl: Result<Option<u32>, String>,
    pub ds_ttl: Result<Option<u32>, String>,
}

impl Delegation {
    pub async fn read(resolver: &TokioResolver, domain: &str) -> Result<Self, DnsError> {
        let apex = PresentationFormat::ZONE.absolute(domain)?;
        let referrals = Referrals::read(resolver, &apex).await?;
        let (servers, options, signers) = (referrals.locate(resolver).await, resolver.options(), Query::query(apex.clone(), RecordType::DS));
        let apex_answers = servers.ask(options.max_active_requests, |ip| Answer::ask(options.timeout, ip, &apex, &apex, RecordType::NS));
        let signer_answers = ask_each(resolver, referrals.by_server.keys().cloned().collect(), &signers, |reply| signer_ttl(&apex, reply));
        let (apex_answers, signer_answers) = join(apex_answers, signer_answers).await;
        let apex_ttls = apex_answers.0.iter().map(|(server, answers)| {
            let served = answers.iter().flatten().find_map(|(_, answer)| if let Answer::Served { ttl, .. } = answer { Some(*ttl) } else { None });
            served.ok_or_else(|| format!("{server} does not state it"))
        });
        let apex_ttl = apex_ttls.process_results(|ttls| ttls.max());
        let ds_ttl = match signer_answers.values().flatten().flatten().max() {
            Some(ttl) => Ok(Some(*ttl)),
            None => signer_answers.iter().find_map(|(server, answer)| Some(format!("{server}: {}", answer.as_ref().err()?))).map_or(Ok(None), Err),
        };
        Ok(Self { apex, parent: referrals.parent, referrals: referrals.by_server, servers, apex_ttl, ds_ttl })
    }

    pub fn lifetime(&self) -> Result<Duration, DnsError> { Ok(self.referral_lifetime()? + self.apex_lifetime()?) }

    pub(crate) fn referral_lifetime(&self) -> Result<Duration, DnsError> {
        let ttls = self.answered()?.into_iter().flat_map(|referral| [referral.ttl, referral.glue_ttl]);
        Ok(Duration::from_secs(ttls.flatten().max().unwrap_or_default().into()))
    }

    pub(crate) fn apex_lifetime(&self) -> Result<Duration, DnsError> {
        let ttl = self.apex_ttl.as_ref().map_err(|reason| DnsError::protocol(format_args!("read how long resolvers hold the delegation of {}", self.apex))(reason.clone()))?;
        Ok(Duration::from_secs(ttl.unwrap_or_default().into()))
    }

    pub async fn share(&self, resolver: &TokioResolver, zone: &Zone) -> Result<Share, DnsError> { self.compared(resolver, zone, |_| true).await }

    pub(crate) async fn referred_share(&self, resolver: &TokioResolver, zone: &Zone) -> Result<Share, DnsError> { self.compared(resolver, zone, |referral| !referral.serves_zone).await }

    async fn compared(&self, resolver: &TokioResolver, zone: &Zone, is_compared: fn(&Referral) -> bool) -> Result<Share, DnsError> {
        let own = NameServers::locate(resolver, zone.servers()?, &BTreeMap::new()).await;
        let named = self.referrals.values().flatten().filter(|referral| is_compared(referral)).flat_map(|referral| &referral.servers).collect::<BTreeSet<_>>();
        let comparisons = self.servers.0.iter().filter(|(server, _)| named.contains(server)).map(|(server, addresses)| own.includes(server, addresses)).collect_vec();
        let is_everywhere = self.referrals.values().all(|referral| referral.as_ref().is_ok_and(|referral| !referral.servers.is_empty()));
        match (comparisons.contains(&Ok(true)), is_everywhere && comparisons.iter().all(|comparison| *comparison == Ok(true))) {
            (true, true) => Ok(Share::Whole),
            (true, false) => Ok(Share::Part),
            (false, _) => {
                self.answered()?;
                let unread = DnsError::protocol(format!("compare the delegation of {} with {zone}", self.apex));
                let is_comparable = comparisons.is_empty() || !own.0.is_empty();
                is_comparable.ok_or_else(|| unread("its provider lists no name servers for it".to_owned()))?;
                comparisons.into_iter().collect::<Result<Vec<_>, _>>().map(|_| Share::None).map_err(unread)
            }
        }
    }

    fn answered(&self) -> Result<Vec<&Referral>, DnsError> { self.referrals.values().map(Result::as_ref).collect::<Result<_, _>>().map_err(|_| unanswered(&self.apex, &self.referrals)) }
}

impl fmt::Display for Delegation {
    fn fmt(&self, line: &mut fmt::Formatter<'_>) -> fmt::Result {
        let Self { apex, parent, referrals, ds_ttl, .. } = self;
        write!(line, "{parent} delegates {apex}")?;
        referrals.iter().try_for_each(|(server, referral)| match referral {
            Ok(Referral { servers, ttl: Some(ttl), .. }) => write!(line, "\n{server} names {} (TTL {ttl})", servers.iter().format(", ")),
            Ok(_) => write!(line, "\n{server} names no server"),
            Err(reason) => write!(line, "\n{server} gives no answer ({reason})"),
        })?;
        match ds_ttl {
            Ok(None) => Ok(()),
            Ok(Some(ttl)) => write!(line, "\na DS record signs it (TTL {ttl})"),
            Err(reason) => write!(line, "\nwhether a DS record signs it is unknown ({reason})"),
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize)]
pub enum Share {
    Whole,
    Part,
    None,
}

impl Zone {
    pub async fn share(&self, resolver: &TokioResolver) -> Result<Share, DnsError> { Delegation::read(resolver, &self.domain).await?.share(resolver, self).await }
}

// --- [OPERATIONS] ----------------------------------------------------------------------

pub(crate) async fn enclosing_zone(resolver: &TokioResolver, closest: Name) -> Result<(Name, BTreeSet<Name>), DnsError> {
    let subject = closest.clone();
    let ancestors = iter::successors(Some(closest), |name| (!name.is_root()).then(|| name.base_name()));
    let zones = stream::iter(ancestors).filter_map(async |name| match resolver.ns_lookup(name.clone()).await {
        Ok(lookup) => Some(name_servers(lookup.answers(), &name)).filter(|names| !names.is_empty()).map(|names| Ok((name, names))),
        Err(error) if error.is_no_records_found() => None,
        Err(error) => Some(Err(DnsError::protocol(format_args!("find the name servers of {name}"))(error))),
    });
    pin!(zones).next().await.ok_or_else(|| DnsError::protocol(format_args!("find the zone that holds {subject}"))("no ancestor of it has name servers"))?
}

async fn ask_each<T>(resolver: &TokioResolver, servers: BTreeSet<Name>, query: &Query, read: impl Fn(&DnsResponse) -> Result<T, String>) -> BTreeMap<Name, Result<T, String>> {
    let read = &read;
    let answers = stream::iter(servers).map(async |server| {
        let answer = ask_server(resolver, &server, query, read).await;
        (server, answer)
    });
    answers.buffered(resolver.options().max_active_requests).collect().await
}

async fn ask_server<T>(resolver: &TokioResolver, server: &Name, query: &Query, read: impl Fn(&DnsResponse) -> Result<T, String>) -> Result<T, String> {
    let replies = stream::iter(addresses(resolver, server).await?).then(|ip| exchange(resolver.options().timeout, SocketAddr::new(ip, 53), query.clone(), false));
    let answers = replies.map(|reply| reply.map_err(|error| error.to_string()).and_then(|reply| read(&reply)));
    let silence = answers.map(|answer| answer.map_or_else(Ok, Err)).try_fold("it has no address".to_owned(), |_, reason| ready(Ok(reason))).await;
    silence.map_or_else(Ok, Err)
}

fn grouped(addresses: impl Iterator<Item = (Name, IpAddr)>) -> BTreeMap<Name, BTreeSet<IpAddr>> { addresses.into_grouping_map().collect::<BTreeSet<_>>().into_iter().collect() }

fn signer_ttl(apex: &Name, reply: &DnsResponse) -> Result<Option<u32>, String> {
    match reply.metadata.response_code {
        _ if reply.metadata.truncation => Err("its answer about DS records is cut short, and TCP gives no other".to_owned()),
        ResponseCode::NoError | ResponseCode::NXDomain => Ok(reply.answers.iter().filter(|record| record.name == *apex && record.record_type() == RecordType::DS).map(|record| record.ttl).max()),
        code => Err(format!("{code} about DS records")),
    }
}

fn unanswered<T>(apex: &Name, by_server: &BTreeMap<Name, Result<T, String>>) -> DnsError {
    let silent = by_server.iter().filter_map(|(server, answer)| Some(format!("{server}: {}", answer.as_ref().err()?)));
    DnsError::protocol(format_args!("read the delegation of {apex}"))(silent.format("; ").to_string())
}
