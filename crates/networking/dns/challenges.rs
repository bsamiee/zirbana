use core::iter;

use hickory_resolver::TokioResolver;
use hickory_resolver::proto::rr::rdata::{CNAME, TXT};
use hickory_resolver::proto::rr::{Name, RData, RecordType};
use serde::{Deserialize, Serialize};
use uuid::Uuid;

use crate::delegation::{Delegation, enclosing_zone};
use crate::errors::DnsError;
use crate::name_servers::{Answer, Answers};
use crate::publications::Publication;
use crate::records::{RecordSet, Ttl, presentation::PresentationFormat};
use crate::zones::ZoneClient;

// --- [TYPES] ---------------------------------------------------------------------------

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ChallengeLocation {
    pub name: Name,
    pub zone: Name,
    pub aliases: Vec<Name>,
}

impl ChallengeLocation {
    pub async fn follow(resolver: &TokioResolver, record: &str) -> Result<Self, DnsError> { Self::locate(resolver, PresentationFormat::ZONE.absolute(record)?, Vec::new()).await }

    async fn locate(resolver: &TokioResolver, name: Name, aliases: Vec<Name>) -> Result<Self, DnsError> {
        let target = async { read_alias(resolver, enclosing_zone(resolver, name.base_name()).await?.0, &name).await };
        let origin = aliases.first().unwrap_or(&name);
        match target.await.map_err(|error| DnsError::protocol(format_args!("follow {origin} at {name}"))(error))? {
            (zone, None) => Ok(Self { name, zone, aliases }),
            (_, Some(target)) if target == name || aliases.contains(&target) => Err(DnsError::refused(name, "its CNAME leads back to a name before it")),
            (_, Some(_)) if aliases.len() == 8 => Err(DnsError::refused(name, "more CNAME records lead to it than resolvers follow")),
            (_, Some(target)) => Box::pin(Self::locate(resolver, target, aliases.into_iter().chain([name]).collect())).await,
        }
    }
}

// --- [OPERATIONS] ----------------------------------------------------------------------

impl ZoneClient {
    pub fn challenge(&self, owner: Uuid, location: &ChallengeLocation, proofs: impl IntoIterator<Item = impl AsRef<str>>) -> Result<Publication, DnsError> {
        let texts = proofs.into_iter().map(|proof| TXT::try_new(iter::once(proof.as_ref().as_bytes())).map(RData::TXT)).collect::<Result<Vec<_>, _>>();
        let texts = texts.map_err(DnsError::protocol(format_args!("write the proofs at {}", location.name)))?;
        let shortest = self.copies().map(|zone| zone.capabilities().ttl.minimum).max();
        let records = RecordSet::new(location.name.clone(), Ttl::Seconds(shortest.unwrap_or_default()), texts)?;
        Ok(Publication::new(self, owner, []).beside_others().revised([records]))
    }
}

async fn read_alias(resolver: &TokioResolver, zone: Name, name: &Name) -> Result<(Name, Option<Name>), DnsError> {
    let servers = Delegation::of(resolver, zone.clone()).await?.serving()?;
    let replies = servers.ask(resolver, |ip| Answer::ask(resolver, ip, &zone, name, RecordType::CNAME)).await;
    let answers = Answers(servers.answers(|ip| replies.get(ip).cloned()));
    let unread = DnsError::protocol(format!("read the CNAME of {name}"));
    match answers.agreed().map_err(&unread)? {
        Answer::Delegated(child) => Box::pin(read_alias(resolver, child.clone(), name)).await,
        Answer::Absent => Ok((zone, None)),
        Answer::Served { values, .. } if let Some(RData::CNAME(CNAME(target))) = values.first() => Ok((zone, Some(target.clone()))),
        answer => Err(unread(answer.to_string())),
    }
}
