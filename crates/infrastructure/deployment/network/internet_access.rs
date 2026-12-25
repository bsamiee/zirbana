use core::fmt;
use core::net::IpAddr;
use core::num::NonZero;
use std::collections::{BTreeMap, BTreeSet};

use ipnet::IpNet;
use itertools::Itertools;
use serde::Serialize;
use zirbana::environment::Environment;
use zirbana::names::Name;
use zirbana::network::{INTERNET, Vpc};
use zirbana::provider::ProviderName;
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
    #[serde(skip_serializing_if = "BTreeMap::is_empty")]
    pub guarded: BTreeMap<Name, Vec<ProviderName>>,
}

impl InternetAccess {
    pub(super) fn of(environment: &Environment, network: &Vpc, desired: BTreeSet<IngressRule>, ready: bool, found: &Observation<Resource>) -> Option<Self> {
        let observed = found.observed.try_as_firewall_ref()?.clone();
        let guarded = environment.members(network).map(|machine| (machine.id.name().clone(), machine.capacity.security_groups().to_vec()));
        let guarded = guarded.filter(|(_, groups)| !groups.is_empty()).collect();
        Some(Self { operators: operators(environment, network), desired, ready, observed, guarded })
    }

    pub(crate) fn admits_operators(&self) -> bool { self.operators.iter().all(|rule| self.ready && self.observed.admits(rule)) }

    #[must_use]
    pub fn shuts_out(&self, caller: IpAddr, port: NonZero<u16>) -> bool {
        let login = IngressRule { protocol: Protocol::Tcp(port.get().into()), source: caller.into() };
        let admits = |rules: &BTreeSet<IngressRule>| rules.iter().any(|rule| rule.covers(&login));
        admits(&self.observed.ingress) && !admits(&self.desired) && !admits(&self.observed.unmanaged)
    }

    fn strangers(&self) -> BTreeSet<IpNet> {
        let reaches = |rule: &&IngressRule| self.operators.iter().any(|operator| rule.protocol.covers(operator.protocol));
        self.observed.unmanaged.iter().filter(reaches).map(|rule| rule.source).filter(|source| self.operators.iter().all(|rule| !rule.source.contains(source))).collect()
    }
}

impl fmt::Display for InternetAccess {
    fn fmt(&self, out: &mut fmt::Formatter<'_>) -> fmt::Result {
        let Self { operators, desired, observed, guarded, .. } = self;
        let sources = operators.iter().map(|rule| rule.source).chain(self.strangers()).unique().join(", ");
        writeln!(out, "SSH answers {}", if sources.is_empty() { "private addresses alone" } else { &sources })?;
        self.strangers().iter().try_for_each(|source| writeln!(out, "  another owner opened SSH to {source}"))?;
        desired.iter().try_for_each(|rule| writeln!(out, "  {} {rule}", if self.ready && observed.admits(rule) { "keep" } else { "open" }))?;
        observed.ingress.difference(desired).try_for_each(|rule| writeln!(out, "  close {rule}"))?;
        observed.unmanaged.difference(desired).try_for_each(|rule| writeln!(out, "  keep {rule}, opened by another owner"))?;
        guarded.iter().try_for_each(|(machine, groups)| writeln!(out, "  {machine} answers what {} admits, as none of these rules reach it", groups.iter().format(", ")))?;
        observed.undecoded.iter().try_for_each(|rule| writeln!(out, "  keep `{rule}` of another owner. It can change who reaches SSH"))
    }
}

// --- [OPERATIONS] ----------------------------------------------------------------------

fn operators(environment: &Environment, network: &Vpc) -> BTreeSet<IngressRule> {
    let ports = environment.public_ssh(network).map(|(_, port)| port.get()).collect::<BTreeSet<_>>();
    ports.into_iter().cartesian_product(network.operators.iter().map(IpNet::trunc)).map(|(port, source)| IngressRule { protocol: Protocol::Tcp(port.into()), source }).collect()
}

pub(crate) fn rules(environment: &Environment, network: &Vpc, ingress: Option<&Ingress>) -> BTreeSet<IngressRule> {
    let public = environment.ingress_ports(network, ingress).cartesian_product(INTERNET).map(|(port, source)| IngressRule { protocol: Protocol::Tcp(port.into()), source });
    operators(environment, network).into_iter().chain(public).collect()
}
