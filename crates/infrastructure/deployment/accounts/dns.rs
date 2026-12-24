use zirbana::provider::DnsZone;
use zirbana_dns::zones::{External, ZoneClient, Zones, azure_dns, cloud_dns, cloudflare, digitalocean, route53};

use super::{AccountError, Accounts};

// --- [OPERATIONS] ----------------------------------------------------------------------

impl Accounts {
    pub(crate) async fn zones(&self, zone: &DnsZone) -> Result<Zones, AccountError> {
        let account = self.scope(zone.credential_scope());
        Ok(match zone {
            DnsZone::External { .. } => External.into(),
            DnsZone::Cloudflare(place) => cloudflare::Zones { client: account.cloudflare(zone.id())?, account: place.at.account.clone() }.into(),
            DnsZone::Digitalocean(_) => digitalocean::Zones { client: account.digitalocean(zone.id())? }.into(),
            DnsZone::Aws(place) => route53::Zones::new(&account.aws(place.at.region.as_deref().unwrap_or("us-east-1"), zone.id()).await?, place.origin.id()).into(),
            DnsZone::Google(place) => cloud_dns::Zones {
                client: account.google(zone.id())?,
                project: place.at.project.clone(),
                managed_zone: place.origin.id().ok_or_else(|| AccountError::Unavailable { target: zone.id().to_string(), missing: "the name of its managed zone" })?.to_owned(),
            }
            .into(),
            DnsZone::Azure(place) => azure_dns::Zones { client: account.azure(zone.id())?, subscription: place.at.subscription.clone(), resource_group: place.at.resource_group.clone() }.into(),
        })
    }

    pub(crate) async fn zone_client(&self, zone: &DnsZone) -> Result<ZoneClient, AccountError> { Ok(self.zones(zone).await?.open(zone.id().domain.as_ref()).await?) }
}

pub(crate) const fn chooses_ttl(zone: &DnsZone) -> bool { matches!(zone, DnsZone::Cloudflare(_) | DnsZone::External { .. }) }
