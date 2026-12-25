use std::sync::Arc;

use zirbana::provider::DnsZone;
use zirbana_accounts::Location;
use zirbana_accounts::aws::Account;
use zirbana_accounts::azure::Subscription;
use zirbana_accounts::digitalocean::Team;
use zirbana_accounts::google::Project;
use zirbana_dns::zones::cloudflare;
use zirbana_dns::{ZoneClient, ZoneProvider};

use super::{AccountError, Accounts};

// --- [OPERATIONS] ----------------------------------------------------------------------

impl Accounts {
    pub(crate) async fn zone_client(&self, zone: &DnsZone) -> Result<ZoneClient, AccountError> {
        let (account, domain) = (self.scope(zone.credential_scope()), zone.id().domain.as_ref());
        let (zones, id): (Arc<dyn ZoneProvider>, _) = match zone {
            DnsZone::External { .. } => return Ok(ZoneClient::external(domain).await?),
            DnsZone::Cloudflare(place) => (Arc::new(cloudflare::Zones { client: account.cloudflare(zone.id())?, account: place.at.account.clone() }), place.origin.id()),
            DnsZone::Digitalocean(place) => (Arc::new(Team::new(account.digitalocean(zone.id())?, None)), place.origin.id()),
            DnsZone::Aws(place) => {
                let config = account.aws(place.at.region.as_deref().unwrap_or("us-east-1"), zone.id()).await?;
                (Arc::new(Account::new(&config, Location::default())), place.origin.id())
            }
            DnsZone::Google(place) => {
                let project = Project { client: account.google(zone.id())?, id: place.at.project.clone(), location: Location::default() };
                (Arc::new(project), place.origin.id())
            }
            DnsZone::Azure(place) => {
                let subscription = Subscription { client: account.azure(zone.id())?, id: place.at.subscription.clone(), group: Some(place.at.resource_group.clone()), location: Location::default() };
                (Arc::new(subscription), place.origin.id())
            }
        };
        Ok(ZoneClient::open(zones, domain, id).await?)
    }
}
