use core::iter;
use std::{
    collections::BTreeMap,
    path::{Path, PathBuf},
};

use futures::future::OptionFuture;
use ipnet::IpNet;
use itertools::Itertools;

use crate::commands::{Privilege, shell};
use crate::errors::MachineError;
use crate::files::{Content, Placement};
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
    let slashed = key.trim_start_matches(|character| !matches!(character, '.' | '/')).starts_with('/');
    let place = if slashed { key.to_owned() } else { key.split('/').map(|part| part.replace('.', "/")).join(".") };
    format!("/proc/sys/{place}")
}

fn profile_path(owner: &str) -> PathBuf { PathBuf::from(format!("/etc/sysctl.d/{owner}.conf")) }

#[must_use]
pub fn profile(settings: &BTreeMap<&str, String>) -> Option<Vec<u8>> {
    (!settings.is_empty()).then(|| settings.iter().format_with("", |(key, value), line| line(&format_args!("{key} = {value}\n"))).to_string().into_bytes())
}

pub async fn observe<'keys>(machine: &Machine, owner: &str, keys: impl IntoIterator<Item = &'keys str>) -> Result<Observation<'keys>, MachineError> {
    let paths = keys.into_iter().map(|key| (key, kernel_path(key))).collect::<Vec<_>>();
    let profile = profile_path(owner);
    let mut files = machine.read_all(paths.iter().map(|(_, path)| Path::new(path)).chain(iter::once(profile.as_path())), Privilege::Root).await?;
    let stored = files.remove(&profile);
    let live = paths
        .iter()
        .filter_map(|(key, path)| Some((*key, files.get(Path::new(path))?)))
        .map(|(key, value)| {
            let value = str::from_utf8(value).map_err(|source| machine.malformed(format!("kernel setting `{key}`"), Some(source.into())))?;
            Ok((key, value.split_ascii_whitespace().join(" ")))
        })
        .collect::<Result<_, MachineError>>()?;
    Ok(Observation { live, profile: stored })
}

pub async fn reconcile(machine: &Machine, owner: &str, settings: &BTreeMap<&str, String>) -> Result<bool, MachineError> {
    const WRITE: &str = r#"
        while test "$#" -gt 0; do
            printf '%s\n' "$2" > "$1" || { printf '%s does not take `%s`\n' "$1" "$2" >&2; exit 1; }
            shift 2
        done"#;
    let observed = observe(machine, owner, settings.keys().copied()).await?;
    let profile = profile(settings);
    let rewrite_profile = observed.profile != profile;
    let changes = settings
        .iter()
        .map(|(&key, desired)| {
            let actual = observed.live.get(key).ok_or_else(|| machine.failed(format!("read kernel setting `{key}`"), None))?;
            Ok((!actual.split_ascii_whitespace().eq(desired.split_ascii_whitespace())).then(|| [kernel_path(key), desired.clone()]))
        })
        .filter_map(Result::transpose)
        .collect::<Result<Vec<_>, MachineError>>()?;
    OptionFuture::from((!changes.is_empty()).then(|| machine.exec(shell(WRITE, changes.iter().flatten()), &[], Privilege::Root))).await.transpose()?;
    let content = profile.map_or(Content::Absent, |bytes| Content::File { bytes, mode: 0o644 });
    machine.place(rewrite_profile.then(|| Placement { path: profile_path(owner), content }).into_iter().collect(), Privilege::Root).await?;
    Ok(!changes.is_empty() || rewrite_profile)
}
