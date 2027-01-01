use core::{fmt, iter, net::IpAddr, pin::pin, time::Duration};
use std::collections::{BTreeMap, BTreeSet};

use futures::{StreamExt, stream};
use hickory_resolver::TokioResolver;
use hickory_resolver::proto::op::{Query, ResponseCode};
use hickory_resolver::proto::rr::{Name, Record, RecordType};
use itertools::{AllEqualValueError, Itertools};
use serde::Serialize;

use crate::errors::DnsError;
use crate::name_servers::{Answer, NameServers, exchange, name_servers};
use crate::{records::presentation::PresentationFormat, zones::Zone};

// --- [TYPES] ---------------------------------------------------------------------------

#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct Referral {
    pub servers: BTreeSet<Name>,
    pub glue: BTreeMap<Name, BTreeSet<IpAddr>>,
    pub ttl: u32,
    pub serves_zone: bool,
}

impl Referral {
    async fn ask(resolver: &TokioResolver, ip: IpAddr, parent: &Name, apex: &Name) -> Result<Self, String> {
        let reply = exchange(resolver, ip, Query::query(apex.clone(), RecordType::NS)).await.map_err(|error| error.to_string())?;
        let is_authoritative = reply.metadata.authoritative;
        let states = |records: &[Record], name: &Name, kind: RecordType| is_authoritative && records.iter().any(|record| record.name == *name && record.record_type() == kind);
        let referring = iter::chain(&reply.authorities, reply.answers.iter().filter(|_| is_authoritative)).filter(|record| record.name == *apex && record.record_type() == RecordType::NS);
        let glue = reply.additionals.iter().filter(|record| apex.zone_of(&record.name) && record.data.ip_addr().is_some());
        let servers = name_servers(referring.clone(), apex);
        let is_answer = !servers.is_empty() || states(&reply.authorities, parent, RecordType::SOA) || states(&reply.answers, apex, RecordType::CNAME);
        match reply.metadata.response_code {
            _ if reply.metadata.truncation => Err("its answer is cut short, and TCP gives no other".to_owned()),
            ResponseCode::NoError | ResponseCode::NXDomain if is_answer => Ok(Self {
                servers,
                glue: grouped(glue.clone().filter_map(|record| Some((record.name.to_lowercase(), record.data.ip_addr()?)))),
                ttl: referring.chain(glue).map(|record| record.ttl).max().unwrap_or_default(),
                serves_zone: states(&reply.answers, apex, RecordType::NS),
            }),
            code => Err(format!("{code} without a delegation")),
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct Delegation {
    pub apex: Name,
    pub parent: Name,
    pub by_server: BTreeMap<Name, Result<Referral, String>>,
    pub servers: NameServers,
    #[serde(skip)]
    parents: NameServers,
}

impl Delegation {
    pub async fn read(resolver: &TokioResolver, domain: &str) -> Result<Self, DnsError> { Self::of(resolver, PresentationFormat::ZONE.absolute(domain)?).await }

    pub(crate) async fn of(resolver: &TokioResolver, apex: Name) -> Result<Self, DnsError> {
        let (parent, names) = enclosing_zone(resolver, apex.base_name()).await?;
        let parents = NameServers::locate(resolver, names, &BTreeMap::new()).await;
        let by_server = parents.hear(resolver, |ip| Referral::ask(resolver, ip, &parent, &apex)).await;
        let referrals = by_server.values().flatten();
        let glue = referrals.clone().flat_map(|referral| &referral.glue).flat_map(|(server, addresses)| addresses.iter().map(move |address| (server.clone(), *address)));
        let servers = NameServers::locate(resolver, referrals.flat_map(|referral| &referral.servers).cloned().collect(), &grouped(glue)).await;
        let is_answered = by_server.values().any(Result::is_ok);
        let delegation = Self { apex, parent, by_server, servers, parents };
        if is_answered { Ok(delegation) } else { Err(delegation.unanswered()) }
    }

    pub(crate) fn serving(self) -> Result<NameServers, DnsError> {
        match self.by_server.values().flatten().map(|referral| referral.servers.is_empty()).all_equal_value() {
            Err(AllEqualValueError(Some(_))) => Err(self.unread(format!("some name servers of {} do not delegate it yet", self.parent))),
            Ok(true) | Err(AllEqualValueError(None)) if self.by_server.values().any(Result::is_err) => Err(self.unanswered()),
            Ok(_) | Err(AllEqualValueError(None)) => Ok(self.servers),
        }
    }

    // --- [LIFETIMES]

    pub async fn lifetime(&self, resolver: &TokioResolver) -> Result<Duration, DnsError> { Ok(self.referral_lifetime()? + self.apex_lifetime(resolver).await?) }

    pub async fn ds_ttl(&self, resolver: &TokioResolver) -> Result<Option<u32>, DnsError> {
        let ttls = self.parents.hear(resolver, |ip| ttl(resolver, ip, &self.parent, &self.apex, RecordType::DS)).await;
        let longest = ttls.values().flatten().flatten().max().copied();
        longest.map_or_else(|| ttls.into_values().find_map(Result::err).map_or(Ok(None), |reason| Err(self.unread(reason))), |ttl| Ok(Some(ttl)))
    }

    pub(crate) fn referral_lifetime(&self) -> Result<Duration, DnsError> {
        let longest = self.answered()?.into_iter().map(|referral| referral.ttl).max();
        Ok(Duration::from_secs(longest.unwrap_or_default().into()))
    }

    pub(crate) async fn apex_lifetime(&self, resolver: &TokioResolver) -> Result<Duration, DnsError> {
        let ttls = self.servers.hear(resolver, |ip| ttl(resolver, ip, &self.apex, &self.apex, RecordType::NS)).await;
        let stated = ttls.into_iter().map(|(server, ttl)| ttl?.ok_or_else(|| format!("{server} states no name servers for it")));
        let longest = stated.process_results(|ttls| ttls.max()).map_err(|reason| self.unread(reason))?;
        Ok(Duration::from_secs(longest.unwrap_or_default().into()))
    }

    // --- [SHARES]

    pub async fn share(&self, resolver: &TokioResolver, zone: &Zone) -> Result<Share, DnsError> {
        let own = NameServers::locate(resolver, zone.servers()?, &BTreeMap::new()).await;
        let named = self.by_server.values().flatten().flat_map(|referral| &referral.servers).collect::<BTreeSet<_>>();
        let comparisons = self.servers.0.iter().filter(|(server, _)| named.contains(server)).map(|(server, addresses)| own.includes(server, addresses)).collect_vec();
        let is_everywhere = self.by_server.values().all(|referral| referral.as_ref().is_ok_and(|referral| !referral.servers.is_empty()));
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

    pub(crate) fn referring(self) -> Self {
        let by_server = self.by_server.into_iter().filter(|(_, referral)| !referral.as_ref().is_ok_and(|referral| referral.serves_zone)).collect();
        Self { by_server, ..self }
    }

    // --- [FAILURES]

    fn answered(&self) -> Result<Vec<&Referral>, DnsError> { self.by_server.values().map(Result::as_ref).collect::<Result<_, _>>().map_err(|_| self.unanswered()) }
    fn unanswered(&self) -> DnsError { self.unread(self.by_server.values().filter_map(|referral| referral.as_ref().err()).join("; ")) }
    fn unread(&self, reason: String) -> DnsError { DnsError::protocol(format_args!("read the delegation of {}", self.apex))(reason) }
}

impl fmt::Display for Delegation {
    fn fmt(&self, line: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(line, "{} delegates {}", self.parent, self.apex)?;
        self.by_server.iter().try_for_each(|(server, referral)| match referral {
            Ok(Referral { servers, .. }) if servers.is_empty() => write!(line, "\n{server} names no server"),
            Ok(Referral { servers, ttl, .. }) => write!(line, "\n{server} names {} (TTL {ttl})", servers.iter().format(", ")),
            Err(reason) => write!(line, "\n{reason}"),
        })
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize)]
pub enum Share {
    Whole,
    Part,
    None,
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

async fn ttl(resolver: &TokioResolver, ip: IpAddr, zone: &Name, name: &Name, kind: RecordType) -> Result<Option<u32>, String> {
    match Answer::ask(resolver, ip, zone, name, kind).await? {
        Answer::Served { ttl, values } => Ok(values.iter().any(|value| value.record_type() == kind).then_some(ttl)),
        Answer::Absent | Answer::Delegated(_) => Ok(None),
        answer @ Answer::Unusable(_) => Err(answer.to_string()),
    }
}

fn grouped(addresses: impl Iterator<Item = (Name, IpAddr)>) -> BTreeMap<Name, BTreeSet<IpAddr>> { addresses.into_grouping_map().collect::<BTreeSet<_>>().into_iter().collect() }
