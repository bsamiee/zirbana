use core::iter;
use std::collections::BTreeMap;

use ipnet::IpNet;

use crate::commands::shell;
use crate::errors::MachineError;
use crate::machine::Machine;
use crate::sysctl;

// --- [VALUES] --------------------------------------------------------------------------

const FAMILIES: [(&str, &str); 2] = [("net.ipv4.ip_forward", "iptables"), ("net.ipv6.conf.all.forwarding", "ip6tables")];

// --- [OPERATIONS] ----------------------------------------------------------------------

pub fn settings<'prefix>(prefixes: impl IntoIterator<Item = &'prefix IpNet>) -> BTreeMap<&'static str, String> {
    let [(ipv4, _), (ipv6, _)] = FAMILIES;
    prefixes.into_iter().map(|prefix| (if prefix.addr().is_ipv4() { ipv4 } else { ipv6 }, "1".to_owned())).collect()
}

pub async fn reconcile(machine: &Machine, owner: &str, prefixes: impl IntoIterator<Item = &IpNet>) -> Result<(), MachineError> {
    const SET: &str = r#"
        policy=$1
        shift
        for command do
            ! "$command" --wait --numeric --list DOCKER-USER >/dev/null 2>&1 || "$command" --wait --policy FORWARD "$policy" || exit
        done"#;
    let (root, settings, kernel) = (machine.root(), settings(prefixes), sysctl::observe(machine, owner, []).await?);
    let ended = FAMILIES.into_iter().filter(|(key, _)| !settings.contains_key(key) && kernel.is_set_by_owner(key) && !kernel.is_kept(key, "1"));
    let accepted = FAMILIES.into_iter().filter(|(key, _)| settings.contains_key(key));
    root.exec(shell(SET).args(iter::chain(["DROP"], ended.map(|(_, command)| command)))).await?;
    sysctl::reconcile(machine, owner, &settings).await?;
    root.exec(shell(SET).args(iter::chain(["ACCEPT"], accepted.map(|(_, command)| command)))).await.map(drop)
}
