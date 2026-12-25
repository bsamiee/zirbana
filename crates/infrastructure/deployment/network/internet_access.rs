use core::fmt;
use core::num::NonZero;
use std::collections::{BTreeMap, BTreeSet};

use ipnet::IpNet;
use itertools::Itertools;
use serde::Serialize;
use zirbana::environment::Environment;
use zirbana::names::Name;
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
    #[serde(skip_serializing_if = "BTreeMap::is_empty")]
    pub guarded: BTreeMap<Name, Vec<String>>,
}

impl InternetAccess {
    pub(super) fn of(environment: &Environment, network: &Vpc, desired: BTreeSet<IngressRule>, ready: bool, found: &Observation<Resource>) -> Option<Self> {
        let observed = found.observed.try_as_firewall_ref()?.clone();
        let guarded = environment.machines.iter().filter(|machine| network.contains(&machine.id) && !machine.capacity.security_groups().is_empty());
        let guarded = guarded.map(|machine| (machine.id.name().clone(), machine.capacity.security_groups().to_vec())).collect();
        Some(Self { operators: operators(environment, network), desired, ready, observed, guarded })
    }

    pub(crate) fn admits_operators(&self) -> bool { self.operators.iter().all(|rule| self.ready && self.observed.admits(rule)) }

    fn strangers(&self) -> BTreeSet<IpNet> {
        let reaches = |rule: &&IngressRule| self.operators.iter().any(|operator| rule.protocol.covers(operator.protocol));
        let sources = self.observed.unmanaged.iter().filter(reaches).map(|rule| rule.source).collect::<BTreeSet<_>>();
        sources.into_iter().filter(|source| self.operators.iter().all(|rule| !rule.source.contains(source))).collect()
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
        observed.undecoded.iter().try_for_each(|rule| writeln!(out, "  keep `{rule}`, opened by another owner. It may reach SSH"))
    }
}

// --- [OPERATIONS] ----------------------------------------------------------------------

fn operators(environment: &Environment, network: &Vpc) -> BTreeSet<IngressRule> {
    let ports = environment.public_ssh_ports(network).map(NonZero::get).collect::<BTreeSet<_>>();
    ports.into_iter().cartesian_product(network.operators.iter().map(IpNet::trunc)).map(|(port, source)| IngressRule { protocol: Protocol::Tcp(port.into()), source }).collect()
}

pub(crate) fn rules(environment: &Environment, network: &Vpc, ingress: Option<&Ingress>) -> BTreeSet<IngressRule> {
    let public = environment.ingress_ports(network, ingress).cartesian_product(INTERNET).map(|(port, source)| IngressRule { protocol: Protocol::Tcp(port.into()), source });
    operators(environment, network).into_iter().chain(public).collect()
}
