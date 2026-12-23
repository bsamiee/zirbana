use std::collections::{BTreeMap, BTreeSet};

use google_cloud_compute_v1::client::Firewalls;
use google_cloud_compute_v1::model::Firewall;
use google_cloud_compute_v1::model::firewall::Allowed;
use google_cloud_gax::options::RequestOptionsBuilder;
use uuid::Uuid;
use zirbana_accounts::google::{Location, optional};
use zirbana_accounts::{Provider, ProviderError};

use super::Ingress;
use crate::networks::google::{Networks, refused};
use crate::networks::{Network, NetworkSpec, is_same};
use crate::operations::Operation;

// --- [OPERATIONS] ----------------------------------------------------------------------

impl Networks {
    pub(super) async fn enable_internet_access(&self, network: &Network, spec: &NetworkSpec, ingress: &Ingress, owner: &str, request: Uuid) -> Result<Option<Operation>, ProviderError> {
        let admitted = |protocol: &str, ports: &BTreeSet<u16>| (protocol.to_owned(), ports.iter().map(u16::to_string).collect::<BTreeSet<_>>());
        let public = [admitted("tcp", &ingress.tcp_ports), admitted("udp", &ingress.udp_ports)].into_iter().filter(|(_, ports)| !ports.is_empty()).collect();
        let internal = spec.prefixes.iter().filter(|prefix| prefix.addr().is_ipv4()).map(ToString::to_string).collect();
        let external = ingress.sources.iter().map(ToString::to_string).collect();
        let desired = [(internal_name(owner), internal, BTreeMap::from([("all".to_owned(), BTreeSet::new())])), (owner.to_owned(), external, public)];
        let firewalls = self.firewalls().await?;
        for (name, sources, traffic) in desired {
            let found = self.firewall(&firewalls, &name, owner).await?;
            let request = Uuid::new_v5(&request, name.as_bytes());
            let answer = match found {
                Some(held) if is_same(Provider::Google, held.network.as_deref().unwrap_or_default(), &network.id) && admits(&held, &sources, &traffic) => continue,
                None if sources.is_empty() || traffic.is_empty() => continue,
                Some(_) if sources.is_empty() || traffic.is_empty() =>
                    firewalls.delete().set_project(&self.project).set_firewall(&name).set_request_id(request.to_string()).with_idempotency(true).send().await,
                found => {
                    let allowed = traffic.into_iter().map(|(protocol, ports)| Allowed::new().set_ip_protocol(protocol).set_ports(ports));
                    let body = Firewall::new().set_name(&name).set_description(owner).set_network(&network.id).set_source_ranges(sources).set_allowed(allowed);
                    match found {
                        Some(_) => firewalls.update().set_project(&self.project).set_firewall(&name).set_request_id(request.to_string()).with_idempotency(true).set_body(body).send().await,
                        None => firewalls.insert().set_project(&self.project).set_request_id(request.to_string()).with_idempotency(true).set_body(body).send().await,
                    }
                }
            };
            return self.submitted(Location::Global, &name, request, answer, "change the network's firewall rule").map(|(operation, _)| Some(operation));
        }
        Ok(None)
    }

    pub(super) async fn disable_internet_access(&self, _: &Network, owner: &str, request: Uuid) -> Result<Option<Operation>, ProviderError> {
        let firewalls = self.firewalls().await?;
        for name in [owner.to_owned(), internal_name(owner)] {
            if self.firewall(&firewalls, &name, owner).await?.is_some() {
                let request = Uuid::new_v5(&request, name.as_bytes());
                let answer = firewalls.delete().set_project(&self.project).set_firewall(&name).set_request_id(request.to_string()).with_idempotency(true).send().await;
                return self.submitted(Location::Global, &name, request, answer, "delete the network's firewall rule").map(|(operation, _)| Some(operation));
            }
        }
        Ok(None)
    }

    async fn firewall(&self, firewalls: &Firewalls, name: &str, owner: &str) -> Result<Option<Firewall>, ProviderError> {
        let found = optional(firewalls.get().set_project(&self.project).set_firewall(name).send().await, "read the network's firewall rule")?;
        found.as_ref().is_none_or(|held| held.description.as_deref() == Some(owner)).ok_or_else(|| refused(name, "the firewall rule belongs to a different owner"))?;
        Ok(found)
    }

    async fn firewalls(&self) -> Result<Firewalls, ProviderError> { self.client.open(async |credentials| Firewalls::builder().with_credentials(credentials).build().await).await }
}

fn internal_name(owner: &str) -> String { format!("{owner}-internal") }

fn admits(held: &Firewall, sources: &BTreeSet<String>, traffic: &BTreeMap<String, BTreeSet<String>>) -> bool {
    let allowed = held.allowed.iter().map(|allowed| (allowed.ip_protocol.clone().unwrap_or_default(), allowed.ports.iter().cloned().collect())).collect::<BTreeMap<_, _>>();
    held.disabled != Some(true) && held.source_ranges.iter().collect::<BTreeSet<_>>().iter().copied().eq(sources) && allowed == *traffic
}
