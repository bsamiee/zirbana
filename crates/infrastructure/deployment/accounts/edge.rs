use uuid::Uuid;
use zirbana::provider::{DnsZone, cloudflare};
use zirbana_accounts::{Observation, Provider};
use zirbana_dns::zones::Zone;
use zirbana_edge::cloudflare::{CacheRules, Tunnels};

use super::{AccountError, Accounts};
use crate::DeploymentError;

// --- [OPERATIONS] ----------------------------------------------------------------------

impl Accounts {
    pub(crate) async fn edge(&self, zone: &DnsZone, tunnel: &cloudflare::Tunnel) -> Result<(Tunnels, CacheRules), DeploymentError> {
        let refused = |reason: &str| DeploymentError::Destination { name: zone.id().to_string(), reason: reason.to_owned() };
        let DnsZone::Cloudflare(place) = zone else { return Err(refused("Cloudflare proxies a tunnel's hostname from a Cloudflare zone alone")) };
        let client = self.scope(tunnel.credential.as_ref()).cloudflare(zone.id())?;
        let tunnels = match place.at.account.as_deref() {
            Some(account) => Tunnels::new(client, account.parse().map_err(|_| refused("the Cloudflare account ID is invalid"))?),
            None => Tunnels::connect(client).await?,
        };
        let bound = self.zone_client(zone).await?;
        let rules = self.cache_rules(zone, bound.zone())?.ok_or_else(|| refused("Cloudflare proxies a tunnel's hostname from a Cloudflare zone alone"))?;
        (bound.zone().observed.account.as_deref().and_then(|account| account.parse::<Uuid>().ok()) == Some(tunnels.id()))
            .ok_or_else(|| refused("Cloudflare proxies a tunnel's hostname from a zone of the tunnel's own account alone"))?;
        Ok((tunnels, rules))
    }

    pub(crate) fn cache_rules(&self, zone: &DnsZone, authority: &Observation<Zone>) -> Result<Option<CacheRules>, AccountError> {
        let client = (authority.observed.provider == Some(Provider::Cloudflare)).then(|| self.scope(zone.credential_scope()).cloudflare(zone.id())).transpose()?;
        Ok(client.map(|client| CacheRules::new(client, authority.identity.id.clone())))
    }
}
