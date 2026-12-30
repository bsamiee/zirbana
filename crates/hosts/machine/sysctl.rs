use core::iter;
use std::collections::{BTreeMap, BTreeSet};
use std::ffi::OsStr;
use std::path::{Path, PathBuf};

use ipnet::IpNet;
use itertools::Itertools;

use crate::commands::detached;
use crate::errors::MachineError;
use crate::files::{Content, Entry};
use crate::machine::Machine;

// --- [VALUES] --------------------------------------------------------------------------

const PROFILES: &str = "/etc/sysctl.d";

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

fn profile_path(owner: &str) -> PathBuf { Path::new(PROFILES).join(format!("{owner}.conf")) }

fn normalized(value: &str) -> String { value.split_ascii_whitespace().join(" ") }

#[must_use]
pub fn profile(settings: &BTreeMap<&str, String>) -> Option<Vec<u8>> {
    (!settings.is_empty()).then(|| settings.iter().format_with("", |(key, value), line| line(&format_args!("{key} = {value}\n"))).to_string().into_bytes())
}

pub async fn observe<'keys>(machine: &Machine, owner: &str, keys: impl IntoIterator<Item = &'keys str>) -> Result<Observation<'keys>, MachineError> {
    let paths = keys.into_iter().map(|key| (key, kernel_path(key))).collect::<Vec<_>>();
    let profile = profile_path(owner);
    let mut files = machine.root().contents::<Vec<u8>>(paths.iter().map(|(_, path)| Path::new(path)).chain(iter::once(profile.as_path()))).await?;
    let values = paths.iter().filter_map(|(key, path)| Some((*key, files.get(Path::new(path))?))).map(|(key, value)| match str::from_utf8(value) {
        Ok(value) => Ok((key, normalized(value))),
        Err(source) => Err(machine.malformed(format!("kernel setting `{key}`"), Some(source.into()))),
    });
    let live = values.collect::<Result<_, _>>()?;
    Ok(Observation { live, profile: files.remove(&profile) })
}

pub async fn reconcile(machine: &Machine, owner: &str, settings: &BTreeMap<&str, String>) -> Result<bool, MachineError> {
    const WRITE: &str = r#"
        write() {
            column=$1
            shift
            while test "$#" -gt 0; do
                eval "value=\$$column"
                printf '%s\n' "$value" 2>/dev/null >"$1" || { refusal="$1 does not take \`$value\`"; return 1; }
                shift 3
            done
        }
        write 2 "$@" && exit
        printf '%s\n' "$refusal" >&2
        write 3 "$@"
        exit 1"#;
    let (root, profile) = (machine.root(), profile_path(owner));
    let (observation, profiles) = tokio::join!(observe(machine, owner, settings.keys().copied()), root.read_folders([Path::new(PROFILES)], ""));
    let (Observation { live, .. }, profiles) = (observation?, profiles?);
    match settings.keys().filter(|key| !live.contains_key(*key)).collect::<Vec<_>>().as_slice() {
        [] => (),
        unknown => return Err(machine.failed(format!("set {}, which its kernel does not have", unknown.iter().format(", ")), None)),
    }
    let contradiction = settings.iter().find_map(|(key, desired)| contradicting(&profiles, &profile, key, desired).map(|(other, value)| (key, other, value)));
    if let Some((key, other, value)) = contradiction {
        return Err(machine.failed(format!("keep {key} in `{}`, as `{}` sets it to `{value}`", profile.display(), other.display()), None));
    }
    let outdated = settings.iter().filter_map(|(key, desired)| live.get(key).filter(|former| **former != normalized(desired)).map(|former| [kernel_path(key), desired.clone(), former.clone()]));
    let changes = outdated.flatten().collect::<Vec<_>>();
    let content = self::profile(settings).map_or(Content::Absent, |bytes| Content::file(bytes, 0o644));
    let writing = async {
        match changes.as_slice() {
            [] => Ok(()),
            changes => root.exec(detached(WRITE).args(changes)).await.map(drop),
        }
    };
    let (placed, ()) = root.configure([(profile, content)], writing).await?;
    Ok(!changes.is_empty() || !placed.is_empty())
}

pub async fn owners(machine: &Machine, prefix: &str) -> Result<BTreeSet<String>, MachineError> {
    let profiles = machine.root().read_folders([Path::new(PROFILES)], prefix).await?;
    let named = profiles.keys().filter(|path| path.extension() == Some(OsStr::new("conf")));
    Ok(named.filter_map(|path| Some(path.file_stem()?.to_str()?.to_owned())).collect())
}

pub async fn kept_by_others<'keys>(machine: &Machine, owner: &str, settings: &BTreeMap<&'keys str, String>) -> Result<BTreeSet<&'keys str>, MachineError> {
    let (own, profiles) = (profile_path(owner), machine.root().read_folders([Path::new(PROFILES)], "").await?);
    let is_kept = |key: &str, desired: &str| stated(&profiles, &own, key).any(|(_, value)| value == normalized(desired));
    Ok(settings.iter().filter(|(key, desired)| is_kept(key, desired)).map(|(key, _)| *key).collect())
}

fn contradicting<'profiles>(profiles: &'profiles BTreeMap<PathBuf, Entry>, own: &Path, key: &str, desired: &str) -> Option<(&'profiles Path, String)> {
    let is_numbered = |path: &Path| path.file_name().is_some_and(|name| name.as_encoded_bytes().first().is_some_and(u8::is_ascii_digit));
    stated(profiles, own, key).find(|(path, value)| !is_numbered(path) && *value != normalized(desired))
}

fn stated<'profiles>(profiles: &'profiles BTreeMap<PathBuf, Entry>, own: &Path, key: &str) -> impl Iterator<Item = (&'profiles Path, String)> {
    let is_another = move |path: &Path| path != own && path.extension() == Some(OsStr::new("conf"));
    profiles.iter().filter(move |(path, _)| is_another(path)).filter_map(move |(path, entry)| match entry {
        Entry::File(text) => {
            let text = String::from_utf8_lossy(text);
            let mut values = text.lines().map(str::trim_ascii).filter(|line| !line.starts_with(['#', ';'])).filter_map(|line| line.trim_start_matches('-').split_once('='));
            values.rfind(|(name, _)| kernel_path(name.trim_ascii()) == kernel_path(key)).map(|(_, value)| (path.as_path(), normalized(value)))
        }
        Entry::Link(_) => None,
    })
}
