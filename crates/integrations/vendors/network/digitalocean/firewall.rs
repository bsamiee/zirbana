use reqwest::Method;
use rsdo::types::{
    FirewallsGetResponseFirewall, FirewallsGetResponseFirewallInboundRulesItem, FirewallsGetResponseFirewallName, FirewallsGetResponseFirewallOutboundRulesItem, FirewallsGetResponseFirewallStatus,
};
use serde::Serialize;
use uuid::Uuid;

use super::{Account, missing, refuse, unique};
use crate::digitalocean::catalog;
use crate::network::Error;
use crate::account::Provider;
use crate::error::sdk;

// --- [POLICY] --------------------------------------------------------------------------

#[derive(Debug, Serialize)]
pub struct FirewallPolicy<'rules> {
    pub name: &'rules FirewallsGetResponseFirewallName,
    pub droplet_ids: &'rules [i64],
    pub tags: &'rules [String],
    pub inbound_rules: &'rules [FirewallsGetResponseFirewallInboundRulesItem],
    pub outbound_rules: &'rules [FirewallsGetResponseFirewallOutboundRulesItem],
}

impl<'rules> FirewallPolicy<'rules> {
    pub fn observed(firewall: &'rules FirewallsGetResponseFirewall) -> Result<Self, Error> {
        Ok(Self {
            name: firewall.name.as_ref().ok_or_else(|| missing("firewall name"))?,
            droplet_ids: firewall.droplet_ids.as_deref().unwrap_or_default(),
            tags: firewall.tags.as_deref().unwrap_or_default(),
            inbound_rules: firewall.inbound_rules.as_deref().unwrap_or_default(),
            outbound_rules: firewall.outbound_rules.as_deref().unwrap_or_default(),
        })
    }
    pub fn applied(&self, firewall: &FirewallsGetResponseFirewall) -> Result<bool, Error> {
        Ok(firewall.status == Some(FirewallsGetResponseFirewallStatus::Succeeded) && firewall.pending_changes.is_empty() && equal(self, &FirewallPolicy::observed(firewall)?)?)
    }
}

// --- [OPERATIONS] ----------------------------------------------------------------------

impl Account<'_> {
    pub async fn firewall(&self, id: Uuid) -> Result<Option<FirewallsGetResponseFirewall>, Error> {
        match self.native()?.firewalls_get(&id).await {
            Ok(response) => response.into_inner().firewall.filter(|firewall| firewall.id.as_deref().is_some_and(|held| held.parse() == Ok(id))).map(Some).ok_or_else(|| missing(id)),
            Err(rsdo::Error::UnexpectedResponse(response)) if response.status().as_u16() == 404 => Ok(None),
            Err(error) => Err(sdk(Provider::Digitalocean, "observe the firewall")(error).into()),
        }
    }

    pub async fn find_firewall(&self, name: &str) -> Result<Option<FirewallsGetResponseFirewall>, Error> {
        let api = self.native()?;
        let rows = catalog(async |page, per_page| {
            let page = api.firewalls_list(Some(page), Some(per_page)).await.map_err(sdk(Provider::Digitalocean, "list firewalls"))?.into_inner();
            let next = page.links.and_then(|links| links.pages).and_then(|pages| pages.subtype_0).and_then(|pages| pages.next);
            Ok((page.firewalls, next))
        })
        .await?;
        let found = unique(name, rows.into_iter().filter(|firewall| firewall.name.as_ref().is_some_and(|held| held.as_str() == name)))?;
        match found {
            None => Ok(None),
            Some(found) => self.firewall(found.id.as_deref().and_then(|id| id.parse().ok()).ok_or_else(|| missing(name))?).await,
        }
    }

    pub async fn write_firewall(&self, known: Option<&FirewallsGetResponseFirewall>, policy: &FirewallPolicy<'_>) -> Result<FirewallsGetResponseFirewall, Error> {
        let (method, id) = match known {
            None => (Method::POST, None),
            Some(known) => {
                let id = self.firewall_basis(known).await?.ok_or_else(|| missing(policy.name.as_str()))?;
                match equal(&FirewallPolicy::observed(known)?, policy)? {
                    true => return Ok(known.clone()),
                    false => (Method::PUT, Some(id.to_string())),
                }
            }
        };
        self.write(method, ["firewalls"].into_iter().chain(id.as_deref()), policy).await.map_err(Error::from)
    }

    pub async fn retire_firewall(&self, known: &FirewallsGetResponseFirewall) -> Result<(), Error> {
        match self.firewall_basis(known).await? {
            None => Ok(()),
            Some(id) => self.remove(["firewalls", &id.to_string()]).await,
        }
    }

    async fn firewall_basis(&self, known: &FirewallsGetResponseFirewall) -> Result<Option<Uuid>, Error> {
        let id = known.id.as_ref().ok_or_else(|| missing("firewall ID"))?;
        let parsed = id.parse().map_err(sdk(Provider::Digitalocean, "decode firewall ID"))?;
        match self.firewall(parsed).await? {
            None => Ok(None),
            Some(observed) if equal(&observed, known)? => Ok(Some(parsed)),
            Some(_) => Err(refuse(id, "the firewall changed after it was observed")),
        }
    }
}

fn equal(left: &impl Serialize, right: &impl Serialize) -> Result<bool, Error> {
    let encode = sdk(Provider::Digitalocean, "compare firewall policies");
    Ok(serde_json::to_value(left).map_err(&encode)? == serde_json::to_value(right).map_err(encode)?)
}
