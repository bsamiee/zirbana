use core::fmt;
use core::num::NonZero;
use std::collections::BTreeSet;

use ipnet::IpNet;
use itertools::Itertools;
use serde::Serialize;
use zirbana::environment::Environment;
use zirbana::network::{INTERNET, Vpc};
use zirbana::route::Ingress;
use zirbana_accounts::Observation;
use zirbana_virtual_networks::resources::{Firewall, IngressRule, Protocol, Resource};

// --- [TYPES] ---------------------------------------------------------------------------

#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct InternetAccess {
    pub operators: BTreeSet<IngressRule>,
    pub desired: BTreeSet<IngressRule>,
    pub ready: bool,
    pub observed: Firewall,
}

impl InternetAccess {
    pub(super) fn of(environment: &Environment, network: &Vpc, ingress: Option<&Ingress>, ready: bool, found: &Observation<Resource>) -> Option<Self> {
        let observed = found.observed.try_as_firewall_ref()?.clone();
        Some(Self { operators: operators(environment, network), desired: rules(environment, network, ingress), ready, observed })
    }

    pub(crate) fn admits_operators(&self) -> bool { self.operators.iter().all(|rule| self.ready && self.observed.admits(rule)) }

    fn strangers(&self) -> BTreeSet<IpNet> {
        let ports = self.operators.iter().map(|rule| rule.ports).unique().collect::<Vec<_>>();
        let reaches = |rule: &&IngressRule| ports.iter().any(|ports| rule.covers(&IngressRule { protocol: Protocol::Tcp, ports: *ports, source: rule.source }));
        let sources = self.observed.unmanaged.iter().filter(reaches).map(|rule| rule.source).collect::<BTreeSet<_>>();
        sources.into_iter().filter(|source| self.operators.iter().all(|rule| !rule.source.contains(source))).collect()
    }
}

impl fmt::Display for InternetAccess {
    fn fmt(&self, out: &mut fmt::Formatter<'_>) -> fmt::Result {
        let Self { operators, desired, observed, .. } = self;
        let sources = operators.iter().map(|rule| rule.source).chain(self.strangers()).unique().join(", ");
        writeln!(out, "SSH answers {}", if sources.is_empty() { "private addresses alone" } else { &sources })?;
        self.strangers().iter().try_for_each(|source| writeln!(out, "  another owner opened SSH to {source}"))?;
        desired.iter().try_for_each(|rule| writeln!(out, "  {} {rule}", if self.ready && observed.admits(rule) { "keep" } else { "open" }))?;
        observed.ingress.difference(desired).try_for_each(|rule| writeln!(out, "  close {rule}"))?;
        observed.unmanaged.difference(desired).try_for_each(|rule| writeln!(out, "  keep {rule}, opened by another owner"))?;
        observed.undecoded.iter().try_for_each(|rule| writeln!(out, "  keep `{rule}`, opened by another owner. It may reach SSH"))
    }
}

// --- [OPERATIONS] ----------------------------------------------------------------------

fn operators(environment: &Environment, network: &Vpc) -> BTreeSet<IngressRule> {
    let ports = environment.public_ssh(network).map(|(_, port)| port.get()).collect::<BTreeSet<_>>();
    ports.into_iter().cartesian_product(network.operators.iter().map(IpNet::trunc)).map(|(port, source)| IngressRule { protocol: Protocol::Tcp, ports: port.into(), source }).collect()
}

pub(crate) fn rules(environment: &Environment, network: &Vpc, ingress: Option<&Ingress>) -> BTreeSet<IngressRule> {
    let public = network.ingress_ports(ingress).cartesian_product(INTERNET).map(|(port, source)| IngressRule { protocol: Protocol::Tcp, ports: port.into(), source });
    operators(environment, network).into_iter().chain(public).collect()
}
