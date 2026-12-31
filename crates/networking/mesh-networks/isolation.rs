use core::fmt::Display;
use core::time::Duration;
use std::collections::BTreeSet;

use ipnet::IpNet;
use itertools::Itertools;
use uuid::Uuid;
use zirbana_firewall::{Family, FirewallError, Ruleset, Table};
use zirbana_machine::facts::network::Interface;
use zirbana_machine::{Machine, MachineError};

// --- [VALUES] --------------------------------------------------------------------------

const NAMESPACE_LINKS: [&str; 2] = ["veth", "netkit"];

// --- [TYPES] ---------------------------------------------------------------------------

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Isolation {
    pub interface: String,
    pub addresses: BTreeSet<IpNet>,
    pub ranges: BTreeSet<IpNet>,
}

impl Isolation {
    pub async fn install(&self, machine: &Machine, owner: Uuid, within: Duration) -> Result<(), FirewallError> { self.ruleset(machine, owner).await?.install(machine, within).await }

    pub async fn is_installed(&self, machine: &Machine, owner: Uuid) -> Result<bool, FirewallError> { Ok(self.ruleset(machine, owner).await?.observe(machine).await?.is_current()) }

    pub async fn remove(machine: &Machine, owner: Uuid) -> Result<(), FirewallError> { Ruleset::remove(machine, &ruleset_name(owner)).await }

    async fn ruleset(&self, machine: &Machine, owner: Uuid) -> Result<Ruleset, MachineError> {
        let Self { interface, addresses, ranges } = self;
        let is_virtual = |interface: &Interface| interface.link.as_ref().and_then(|link| link.kind.as_deref()).is_some_and(|kind| NAMESPACE_LINKS.contains(&kind));
        let uplinks = Interface::observe(machine).await?.into_iter().filter(|interface| is_virtual(interface) && interface.routable_addresses().next().is_some());
        let uplinks = uplinks.map(|interface| interface.name).chain(["lo".to_owned()]).collect::<BTreeSet<_>>();
        let claimed = rules("saddr", addresses, "drop");
        let routed = rules("saddr", ranges, format_args!("fib saddr oifname \"{interface}\" drop"));
        let reached = rules("daddr", addresses, "drop");
        let containers = format!("meta iifkind {{ {} }} iifname != {{ {} }} accept", quoted(NAMESPACE_LINKS), quoted(uplinks.iter().map(String::as_str)));
        let packets = format!(
            r#"
    chain prerouting {{
        type filter hook prerouting priority raw; policy accept;
        iifname {{ "lo", "{interface}" }} accept
        {claimed}
        {routed}
        meta iifkind "bridge" accept
        {containers}
        {reached}
    }}
    chain postrouting {{
        type filter hook postrouting priority filter; policy accept;
        oifname {{ "lo", "{interface}" }} accept
        {reached}
    }}"#
        );
        let frames = format!(
            "
    chain input {{
        type filter hook input priority filter; policy accept;
        meta iifkind {{ {} }} accept
        {reached}
    }}",
            quoted(NAMESPACE_LINKS)
        );
        let name = ruleset_name(owner);
        let tables = [(Family::Inet, packets), (Family::Bridge, frames)].map(|(family, body)| Table { family, name: name.clone(), body });
        Ok(Ruleset { name, comment: format!("Addresses of a mesh, for its interface `{interface}` alone"), tables: tables.into() })
    }
}

// --- [OPERATIONS] ----------------------------------------------------------------------

fn ruleset_name(owner: Uuid) -> String { format!("mesh-{}", owner.simple()) }

fn quoted<'name>(names: impl IntoIterator<Item = &'name str>) -> String { names.into_iter().format_with(", ", |name, write| write(&format_args!("\"{name}\""))).to_string() }

fn rules(field: &str, ranges: &BTreeSet<IpNet>, statement: impl Display) -> String {
    let families = ranges.iter().chunk_by(|range| match range {
        IpNet::V4(_) => "ip",
        IpNet::V6(_) => "ip6",
    });
    let lines = families.into_iter().map(|(family, ranges)| format!("{family} {field} {{ {} }} {statement}", ranges.format(", ")));
    lines.collect_vec().join("\n        ")
}
