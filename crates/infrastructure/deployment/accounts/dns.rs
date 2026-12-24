use zirbana::provider::DnsZone;
use zirbana_accounts::Location;
use zirbana_accounts::aws::Account;
use zirbana_accounts::azure::Subscription;
use zirbana_accounts::digitalocean::Team;
use zirbana_accounts::google::Project;
use zirbana_dns::zones::{ZoneClient, Zones, cloudflare};

use super::{AccountError, Accounts};

// --- [OPERATIONS] ----------------------------------------------------------------------

impl Accounts {
    pub(crate) async fn zone_client(&self, zone: &DnsZone) -> Result<ZoneClient, AccountError> {
        let (account, domain) = (self.scope(zone.credential_scope()), zone.id().domain.as_ref());
        let (zones, id): (Zones, _) = match zone {
            DnsZone::External { .. } => return Ok(ZoneClient::external(domain).await?),
            DnsZone::Cloudflare(place) => (cloudflare::Zones { client: account.cloudflare(zone.id())?, account: place.at.account.clone() }.into(), place.origin.id()),
            DnsZone::Digitalocean(_) => (Team::new(account.digitalocean(zone.id())?, None).into(), None),
            DnsZone::Aws(place) => {
                let config = account.aws(place.at.region.as_deref().unwrap_or("us-east-1"), zone.id()).await?;
                (Account::new(&config, Location::default()).into(), place.origin.id())
            }
            DnsZone::Google(place) => {
                let project = Project { client: account.google(zone.id())?, id: place.at.project.clone(), location: Location::default() };
                (project.into(), place.origin.id())
            }
            DnsZone::Azure(place) => {
                let subscription = Subscription { client: account.azure(zone.id())?, id: place.at.subscription.clone(), group: Some(place.at.resource_group.clone()), location: Location::default() };
                (subscription.into(), None)
            }
        };
        Ok(zones.open(domain, id).await?)
    }
}
