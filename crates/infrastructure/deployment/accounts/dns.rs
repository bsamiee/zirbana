use zirbana::provider::DnsZone;
use zirbana_dns::{ZoneClient, Zones, azure_dns, cloud_dns, cloudflare, digitalocean, route53};

use super::{AccountError, Accounts};

// --- [OPERATIONS] ----------------------------------------------------------------------

impl Accounts {
    pub async fn zones(&self, zone: &DnsZone) -> Result<Zones, AccountError> {
        let account = self.scope(zone.credential_scope());
        Ok(match zone {
            DnsZone::External { .. } => Zones::External,
            DnsZone::Cloudflare(place) => Zones::Cloudflare(cloudflare::Zones::new(account.cloudflare(zone.id())?, place.account.clone())),
            DnsZone::Digitalocean(_) => Zones::Digitalocean(digitalocean::Zones::new(account.digitalocean(zone.id())?)),
            DnsZone::Aws(place) => Zones::Route53(route53::Zones::new(&account.aws(place.region.as_deref().unwrap_or("us-east-1"), zone.id()).await?, Some(&place.hosted_zone))),
            DnsZone::Google(place) => Zones::CloudDns(cloud_dns::Zones::new(account.google(zone.id())?, place.project.clone(), place.managed_zone.clone())),
            DnsZone::Azure(place) => Zones::AzureDns(azure_dns::Zones::new(account.azure(zone.id())?, place.subscription.clone(), place.resource_group.clone())),
        })
    }

    pub async fn zone_client(&self, zone: &DnsZone) -> Result<ZoneClient, AccountError> { Ok(self.zones(zone).await?.open(zone.id().domain.as_ref()).await?) }
}
