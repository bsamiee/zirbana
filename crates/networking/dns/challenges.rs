use core::iter;

use hickory_resolver::TokioResolver;
use hickory_resolver::proto::rr::rdata::{CNAME, TXT};
use hickory_resolver::proto::rr::{Name, RData, RecordType};
use serde::{Deserialize, Serialize};
use uuid::Uuid;

use crate::delegation::{Referrals, enclosing_zone};
use crate::errors::DnsError;
use crate::name_servers::{Absence, Answer};
use crate::publications::Publication;
use crate::records::{RecordSet, Ttl, presentation::PresentationFormat};
use crate::zones::ZoneClient;

// --- [VALUES] --------------------------------------------------------------------------

const ALIAS_LIMIT: usize = 8;

// --- [TYPES] ---------------------------------------------------------------------------

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Alias {
    pub name: Name,
    pub target: Name,
    pub ttl: u32,
}

impl Alias {
    async fn read(resolver: &TokioResolver, zone: Name, name: &Name) -> Result<(Name, Option<Self>), DnsError> {
        let (servers, options) = (Referrals::read(resolver, &zone).await?.servers(resolver).await?, resolver.options());
        let answers = servers.ask(options.max_active_requests, |ip| Answer::ask(options.timeout, ip, &zone, name, RecordType::CNAME)).await;
        let unread = DnsError::protocol(format!("read the CNAME of {name}"));
        match answers.agreed().map_err(&unread)? {
            Answer::Absent(Absence::Delegated(child)) => Box::pin(Self::read(resolver, child.clone(), name)).await,
            Answer::Absent(Absence::Record | Absence::Name | Absence::Wildcard) => Ok((zone, None)),
            Answer::Served { ttl, values } if let Some(RData::CNAME(CNAME(target))) = values.first() => Ok((zone, Some(Self { name: name.clone(), target: target.clone(), ttl: *ttl }))),
            answer => Err(unread(answer.to_string())),
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ChallengeLocation {
    pub name: Name,
    pub zone: Name,
    pub aliases: Vec<Alias>,
}

impl ChallengeLocation {
    pub async fn follow(resolver: &TokioResolver, record: &str) -> Result<Self, DnsError> { Self::locate(resolver, PresentationFormat::ZONE.absolute(record)?, Vec::new()).await }

    async fn locate(resolver: &TokioResolver, name: Name, aliases: Vec<Alias>) -> Result<Self, DnsError> {
        let alias = async { Alias::read(resolver, enclosing_zone(resolver, name.base_name()).await?.0, &name).await };
        let origin = aliases.first().map_or(&name, |alias| &alias.name);
        match alias.await.map_err(|error| DnsError::protocol(format_args!("follow {origin} at {name}"))(error))? {
            (zone, None) => Ok(Self { name, zone, aliases }),
            (_, Some(alias)) if alias.target == name || aliases.iter().any(|earlier| earlier.name == alias.target) => Err(DnsError::refused(name, "its CNAME leads back to a name before it")),
            (_, Some(_)) if aliases.len() == ALIAS_LIMIT => Err(DnsError::refused(name, "more CNAME records lead to it than resolvers follow")),
            (_, Some(alias)) => Box::pin(Self::locate(resolver, alias.target.clone(), aliases.into_iter().chain([alias]).collect())).await,
        }
    }
}

// --- [OPERATIONS] ----------------------------------------------------------------------

impl ZoneClient {
    pub fn challenge(&self, owner: Uuid, location: &ChallengeLocation, proofs: impl IntoIterator<Item = impl AsRef<str>>) -> Result<Publication, DnsError> {
        let texts = proofs.into_iter().map(|proof| TXT::try_new(iter::once(proof.as_ref().as_bytes())).map(RData::TXT)).collect::<Result<Vec<_>, _>>();
        let texts = texts.map_err(DnsError::protocol(format_args!("write the proofs at {}", location.name)))?;
        let records = RecordSet::new(location.name.clone(), Ttl::Seconds(self.capabilities().ttl.minimum), texts)?;
        Ok(Publication::new(self.zone.clone(), owner, []).beside_others().revised([records]))
    }
}
