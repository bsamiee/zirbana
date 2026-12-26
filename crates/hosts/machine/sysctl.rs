use std::{collections::BTreeMap, path::PathBuf};

use ipnet::IpNet;
use itertools::Itertools;

use crate::commands::{Privilege, shell};
use crate::errors::MachineError;
use crate::files::{Content, Placement};
use crate::machine::Machine;

// --- [OPERATIONS] ----------------------------------------------------------------------

#[must_use]
pub const fn forwarding_key(prefix: IpNet) -> &'static str {
    match prefix {
        IpNet::V4(_) => "net.ipv4.ip_forward",
        IpNet::V6(_) => "net.ipv6.conf.all.forwarding",
    }
}

pub async fn reconcile(machine: &Machine, owner: &str, settings: &BTreeMap<&str, String>) -> Result<bool, MachineError> {
    const READ: &str = r#"for path do cat -- "$path" && printf '\0' || exit; done"#;
    const WRITE: &str = r#"
        while test "$#" -gt 0; do
            printf '%s\n' "$2" > "$1" || { printf '%s does not take `%s`\n' "$1" "$2" >&2; exit 1; }
            shift 2
        done"#;
    let live = settings.iter().map(|(key, value)| {
        let is_slashed = key.trim_start_matches(|character| !matches!(character, '.' | '/')).starts_with('/');
        let place = if is_slashed { (*key).to_owned() } else { key.split('/').map(|part| part.replace('.', "/")).join(".") };
        [format!("/proc/sys/{place}"), value.clone()]
    });
    let live = live.collect::<Vec<_>>();
    let path = PathBuf::from(format!("/etc/sysctl.d/{owner}.conf"));
    let profile = settings.iter().format_with("", |(key, value), line| line(&format_args!("{key} = {value}\n"))).to_string().into_bytes();
    let reply = machine.exec(shell(READ, live.iter().map(|[setting, _]| setting)), &[], Privilege::User).await?;
    let is_active = machine
        .nul_records("kernel settings", &reply)?
        .iter()
        .eq_by(settings.values(), |[current], desired| String::from_utf8_lossy(current).split_ascii_whitespace().eq(desired.split_ascii_whitespace()));
    let is_kept = machine.read(&path, Privilege::Root).await?.unwrap_or_default() == profile;
    if !is_active {
        machine.exec(shell(WRITE, live.iter().flatten()), &[], Privilege::Root).await?;
    }
    if !is_kept {
        let content = if profile.is_empty() { Content::Absent } else { Content::File { bytes: profile, mode: 0o644 } };
        machine.place(vec![Placement { path, content }], Privilege::Root).await?;
    }
    Ok(!is_active || !is_kept)
}
