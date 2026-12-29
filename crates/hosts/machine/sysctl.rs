use core::iter;
use std::collections::BTreeMap;
use std::path::{Path, PathBuf};

use ipnet::IpNet;
use itertools::Itertools;

use crate::commands::{Privilege, shell};
use crate::errors::MachineError;
use crate::files::Content;
use crate::machine::Machine;

// --- [TYPES] ---------------------------------------------------------------------------

#[derive(Debug)]
pub struct Observation<'keys> {
    pub live: BTreeMap<&'keys str, String>,
    pub profile: Option<Vec<u8>>,
}

// --- [OPERATIONS] ----------------------------------------------------------------------

#[must_use]
pub const fn forwarding_key(prefix: IpNet) -> &'static str {
    match prefix {
        IpNet::V4(_) => "net.ipv4.ip_forward",
        IpNet::V6(_) => "net.ipv6.conf.all.forwarding",
    }
}

fn kernel_path(key: &str) -> String {
    let swapped = |character| match character {
        '.' => '/',
        '/' => '.',
        other => other,
    };
    let path = match key.chars().find(|character| matches!(character, '.' | '/')) {
        Some('/') => key.to_owned(),
        _ => key.chars().map(swapped).collect(),
    };
    format!("/proc/sys/{path}")
}

fn profile_path(owner: &str) -> PathBuf { PathBuf::from(format!("/etc/sysctl.d/{owner}.conf")) }

fn normalized(value: &str) -> String { value.split_ascii_whitespace().join(" ") }

#[must_use]
pub fn profile(settings: &BTreeMap<&str, String>) -> Option<Vec<u8>> {
    (!settings.is_empty()).then(|| settings.iter().format_with("", |(key, value), line| line(&format_args!("{key} = {value}\n"))).to_string().into_bytes())
}

pub async fn observe<'keys>(machine: &Machine, owner: &str, keys: impl IntoIterator<Item = &'keys str>) -> Result<Observation<'keys>, MachineError> {
    let paths = keys.into_iter().map(|key| (key, kernel_path(key))).collect::<Vec<_>>();
    let profile = profile_path(owner);
    let mut files = machine.read_all(paths.iter().map(|(_, path)| Path::new(path)).chain(iter::once(profile.as_path())), Privilege::Root).await?;
    let values = paths.iter().filter_map(|(key, path)| Some((*key, files.get(Path::new(path))?))).map(|(key, value)| match str::from_utf8(value) {
        Ok(value) => Ok((key, normalized(value))),
        Err(source) => Err(machine.malformed(format!("kernel setting `{key}`"), Some(source.into()))),
    });
    let live = values.collect::<Result<_, _>>()?;
    Ok(Observation { live, profile: files.remove(&profile) })
}

pub async fn reconcile(machine: &Machine, owner: &str, settings: &BTreeMap<&str, String>) -> Result<bool, MachineError> {
    const WRITE: &str = r#"
        while test "$#" -gt 0; do
            printf '%s\n' "$2" > "$1" || { printf '%s does not take `%s`\n' "$1" "$2" >&2; exit 1; }
            shift 2
        done"#;
    let Observation { live, .. } = observe(machine, owner, settings.keys().copied()).await?;
    match settings.keys().filter(|key| !live.contains_key(*key)).collect::<Vec<_>>().as_slice() {
        [] => (),
        unknown => return Err(machine.failed(format!("set {}, which its kernel does not have", unknown.iter().format(", ")), None)),
    }
    let changes = settings.iter().filter(|(key, desired)| live.get(*key) != Some(&normalized(desired))).flat_map(|(key, desired)| [kernel_path(key), desired.clone()]).collect::<Vec<_>>();
    match changes.as_slice() {
        [] => (),
        changes => drop(machine.exec(shell(WRITE, changes), &[], Privilege::Root).await?),
    }
    let content = profile(settings).map_or(Content::Absent, |bytes| Content::file(bytes, 0o644));
    let placed = machine.place([(profile_path(owner), content)], Privilege::Root).await?;
    Ok(!changes.is_empty() || !placed.is_empty())
}
