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
    others: BTreeMap<PathBuf, BTreeMap<String, String>>,
}

impl Observation<'_> {
    fn stated(&self, key: &str) -> impl Iterator<Item = (&Path, &String)> {
        let path = kernel_path(key);
        self.others.iter().filter_map(move |(file, settings)| Some((file.as_path(), settings.get(&path)?)))
    }

    pub fn is_kept(&self, key: &str, desired: &str) -> bool { self.stated(key).any(|(_, value)| *value == normalized(desired)) }
}

// --- [OPERATIONS] ----------------------------------------------------------------------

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

fn is_profile(path: &Path) -> bool { path.extension() == Some(OsStr::new("conf")) }

fn normalized(value: &str) -> String { value.split_ascii_whitespace().join(" ") }

pub fn profile(settings: &BTreeMap<&str, String>) -> Option<Vec<u8>> {
    (!settings.is_empty()).then(|| settings.iter().format_with("", |(key, value), line| line(&format_args!("{key} = {value}\n"))).to_string().into_bytes())
}

fn assigned(profile: &[u8]) -> BTreeMap<String, String> {
    let text = String::from_utf8_lossy(profile);
    let lines = text.lines().map(str::trim_ascii).filter(|line| !line.starts_with(['#', ';'])).filter_map(|line| line.trim_start_matches('-').split_once('='));
    lines.map(|(key, value)| (kernel_path(key.trim_ascii()), normalized(value))).collect()
}

pub async fn observe<'keys>(machine: &Machine, owner: &str, keys: impl IntoIterator<Item = &'keys str>) -> Result<Observation<'keys>, MachineError> {
    let (root, paths) = (machine.root(), keys.into_iter().map(|key| (key, kernel_path(key))).collect::<Vec<_>>());
    let own = profile_path(owner);
    let read = paths.iter().map(|(_, path)| Path::new(path)).chain([own.as_path()]);
    let (values, entries) = tokio::join!(root.contents::<Vec<u8>>(read), root.read_folders([Path::new(PROFILES)], ""));
    let mut values = values?;
    let profile = values.remove(&own);
    let files = entries?.into_iter().filter_map(|(path, entry)| if let Entry::File(text) = entry { Some((path, text)) } else { None });
    let others = files.filter(|(path, _)| is_profile(path) && *path != own).map(|(path, text)| (path, assigned(&text))).collect();
    let live = paths.iter().filter_map(|(key, path)| Some((*key, normalized(&String::from_utf8_lossy(values.get(Path::new(path))?)))));
    Ok(Observation { live: live.collect(), profile, others })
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
    let (root, profile, observation) = (machine.root(), profile_path(owner), observe(machine, owner, settings.keys().copied()).await?);
    match settings.keys().filter(|key| !observation.live.contains_key(*key)).collect::<Vec<_>>().as_slice() {
        [] => (),
        unknown => return Err(machine.failed(format!("set {}, which its kernel does not have", unknown.iter().format(", ")), None)),
    }
    let is_numbered = |path: &Path| path.file_name().is_some_and(|name| name.as_encoded_bytes().first().is_some_and(u8::is_ascii_digit));
    let contradiction = settings.iter().find_map(|(key, desired)| Some((key, observation.stated(key).find(|(path, value)| !is_numbered(path) && **value != normalized(desired))?)));
    if let Some((key, (other, value))) = contradiction {
        return Err(machine.failed(format!("keep {key} in `{}`, as `{}` sets it to `{value}`", profile.display(), other.display()), None));
    }
    let outdated =
        settings.iter().filter_map(|(key, desired)| observation.live.get(key).filter(|former| **former != normalized(desired)).map(|former| [kernel_path(key), desired.clone(), former.clone()]));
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
    Ok(profiles.keys().filter(|path| is_profile(path)).filter_map(|path| Some(path.file_stem()?.to_str()?.to_owned())).collect())
}
