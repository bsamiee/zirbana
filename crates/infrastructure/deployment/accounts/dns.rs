use zirbana::provider::DnsZone;
use zirbana_accounts::Location;
use zirbana_accounts::aws::Account;
use zirbana_accounts::azure::Subscription;
use zirbana_accounts::digitalocean::Team;
use zirbana_accounts::google::Project;
use zirbana_dns::zones::{ZoneClient, Zones, azure_dns, cloud_dns, cloudflare, digitalocean, route53};

use super::{AccountError, Accounts};

// --- [OPERATIONS] ----------------------------------------------------------------------

impl Accounts {
    pub(crate) async fn zone_client(&self, zone: &DnsZone) -> Result<ZoneClient, AccountError> {
        let (account, domain) = (self.scope(zone.credential_scope()), zone.id().domain.as_ref());
        let (zones, id): (Zones, _) = match zone {
            DnsZone::External { .. } => return Ok(ZoneClient::external(domain).await?),
            DnsZone::Cloudflare(place) => (cloudflare::Zones { client: account.cloudflare(zone.id())?, account: place.account.clone() }.into(), None),
            DnsZone::Digitalocean(_) => (digitalocean::Zones::from(Team::new(account.digitalocean(zone.id())?, None)).into(), None),
            DnsZone::Aws(place) => {
                let config = account.aws(place.region.as_deref().unwrap_or("us-east-1"), zone.id()).await?;
                (route53::Zones::new(Account::new(&config, Location::default())).into(), Some(&place.hosted_zone))
            }
            DnsZone::Google(place) => {
                let project = Project { client: account.google(zone.id())?, id: place.project.clone(), location: Location::default() };
                (cloud_dns::Zones::from(project).into(), Some(&place.managed_zone))
            }
            DnsZone::Azure(place) => {
                let subscription = Subscription { client: account.azure(zone.id())?, id: place.subscription.clone(), group: Some(place.resource_group.clone()), location: Location::default() };
                (azure_dns::Zones::from(subscription).into(), None)
            }
        };
        Ok(zones.open(domain, id.map(String::as_str)).await?)
    }
}
