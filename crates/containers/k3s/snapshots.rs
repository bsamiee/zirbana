use core::time::Duration;
use std::collections::{BTreeMap, BTreeSet};
use std::path::Path;

use base64::{Engine, engine::general_purpose::STANDARD};
use bytesize::ByteSize;
use futures::future::join_all;
use itertools::Itertools;
use jiff::Timestamp;
use kube::Api;
use kube::api::ListParams;
use kube::core::{ApiResource, GroupVersionKind, Object};
use secrecy::ExposeSecret;
use serde::de::IgnoredAny;
use serde::{Deserialize, Serialize};
use tokio::time::{Instant, sleep};
use zirbana_accounts::aws_sdk::AccessKey;
use zirbana_kubernetes::{Cluster, KubernetesError};
use zirbana_machine::Machine;
use zirbana_machine::commands::shell;

use crate::configuration::{NodeName, ObjectStorage, Token, TokenHash};
use crate::convergence::{Members, PAUSE};
use crate::errors::K3sError;
use crate::members::{BINARY, BootstrapKey, DATA, RECORDS, SNAPSHOTS};

// --- [VALUES] --------------------------------------------------------------------------

const CONTENT: &str = r#"
    content() {
        case $1 in
            *.zip) test "$(tail -c 22 "$1" | head -c 4 | od -An -tx1 | tr -d ' ')" = 504b0506 && gzip -dc <"$1";;
            *) cat "$1";;
        esac
    }"#;

// --- [TYPES] ---------------------------------------------------------------------------

// --- [SNAPSHOTS]

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, derive_more::Display)]
#[serde(rename_all = "camelCase")]
pub enum Storage {
    #[display("the disk of `{_0}`")]
    Server(NodeName),
    #[display("`{_0}`")]
    Bucket(String),
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub enum Content {
    Complete { bytes: Option<u64> },
    Failed { reason: Option<String> },
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct File {
    pub storage: Storage,
    pub content: Content,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct Snapshot {
    pub name: String,
    pub taken: Timestamp,
    pub token: Option<TokenHash>,
    pub files: Vec<File>,
}

impl Snapshot {
    pub fn complete(&self) -> impl Iterator<Item = &Storage> { self.files.iter().filter(|file| matches!(file.content, Content::Complete { .. })).map(|file| &file.storage) }

    fn failure(&self) -> Option<&String> {
        self.files.iter().find_map(|file| match &file.content {
            Content::Failed { reason } => reason.as_ref(),
            Content::Complete { .. } => None,
        })
    }

    pub fn opens_with(&self, token: &Token) -> Result<(), Unrestorable> {
        let name = || self.name.clone();
        let given = token.hash();
        match &self.token {
            _ if self.complete().next().is_none() => Err(Unrestorable::Incomplete { name: name() }),
            None => Err(Unrestorable::UnknownToken { name: name() }),
            Some(recorded) if *recorded != given => Err(Unrestorable::OtherToken { name: name(), recorded: recorded.clone(), given }),
            Some(_) => Ok(()),
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq, thiserror::Error)]
pub enum Unrestorable {
    #[error("snapshot `{name}` has no complete file")]
    Incomplete { name: String },
    #[error("nothing says which token opens snapshot `{name}`. State the hash of the token its cluster had at that time")]
    UnknownToken { name: String },
    #[error("snapshot `{name}` opens with the token of hash {recorded}, and the given one has {given}")]
    OtherToken { name: String, recorded: TokenHash, given: TokenHash },
}

#[derive(Debug)]
pub struct Expiry {
    pub expired: Vec<Snapshot>,
    pub failed: BTreeMap<NodeName, K3sError>,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, strum::EnumString)]
#[strum(serialize_all = "lowercase")]
pub(crate) enum Integrity {
    Absent,
    Damaged,
    Whole,
}

// --- [RECORDS]

#[derive(Debug, Clone, Deserialize)]
#[serde(rename_all = "camelCase")]
struct Spec {
    snapshot_name: String,
    node_name: String,
    #[serde(default)]
    location: String,
    s3: Option<IgnoredAny>,
}

#[derive(Debug, Clone, Default, Deserialize)]
#[serde(rename_all = "camelCase")]
struct Status {
    creation_time: Option<Timestamp>,
    ready_to_use: Option<bool>,
    size: Option<String>,
    error: Option<Failure>,
}

#[derive(Debug, Clone, Deserialize)]
struct Failure {
    message: Option<String>,
}

// --- [OPERATIONS] ----------------------------------------------------------------------

// --- [LISTING]

impl Members<'_> {
    pub async fn snapshots(&self) -> Result<Vec<Snapshot>, K3sError> { list(&self.connect().await?).await }

    pub async fn snapshots_on_disk(&self) -> Result<Vec<Snapshot>, K3sError> {
        let disks = join_all(self.machines.iter().map(async |(node, server)| on_disk(node, &server.current().await?).await)).await;
        Ok(joined(disks.into_iter().collect::<Result<Vec<_>, _>>()?.into_iter().flatten()))
    }
}

async fn list(cluster: &Cluster) -> Result<Vec<Snapshot>, K3sError> {
    let kind = ApiResource::from_gvk(&GroupVersionKind::gvk("k3s.cattle.io", "v1", "ETCDSnapshotFile"));
    let files = Api::<Object<Spec, Status>>::all_with(cluster.api().clone(), &kind).list(&ListParams::default()).await.map_err(KubernetesError::from)?;
    Ok(joined(files.items.into_iter().map(Snapshot::from)))
}

async fn on_disk(node: &NodeName, server: &Machine) -> Result<Vec<Snapshot>, K3sError> {
    const SUBJECT: &str = "list of snapshots";
    const LIST: &str = r#"
        cd "$1" 2>/dev/null || exit 0
        for file in *; do
            case $file in *.part) continue;; esac
            test -f "$file" || continue
            printf '%s\0%s\0%s\0%s\0' "$file" "$(stat -c %s "$file")" "$(stat -c %Y "$file")" "$(content "$file" 2>/dev/null | records | base64 -w 0)"
        done"#;
    let reply = server.root().exec(shell(&format!("{CONTENT}\n{RECORDS}\n{LIST}")).args([SNAPSHOTS])).await?;
    let snapshots = server.records::<4>(SUBJECT, &reply)?.into_iter().map(|record| {
        let [name, bytes, modified, records] = record.map(String::from_utf8_lossy);
        let taken = suffix(&name).map_or_else(|| modified.parse(), Ok).ok().and_then(|seconds| Timestamp::from_second(seconds).ok())?;
        let key = BootstrapKey::newest(&STANDARD.decode(records.as_bytes()).ok()?);
        let content = match &key {
            Some(_) => Content::Complete { bytes: Some(bytes.parse().ok()?) },
            None => Content::Failed { reason: None },
        };
        let token = key.map(|key| key.token);
        Some(Snapshot { name: name.into_owned(), taken, token, files: vec![File { storage: Storage::Server(node.clone()), content }] })
    });
    snapshots.collect::<Option<Vec<_>>>().ok_or_else(|| server.malformed(SUBJECT, None).into())
}

fn joined(snapshots: impl IntoIterator<Item = Snapshot>) -> Vec<Snapshot> {
    let by_name = snapshots.into_iter().map(|snapshot| (snapshot.name.clone(), snapshot)).into_grouping_map();
    let whole = by_name.reduce(|snapshot, _, other| Snapshot { token: snapshot.token.or(other.token), files: [snapshot.files, other.files].concat(), ..snapshot });
    whole.into_values().sorted_by(|left, right| (left.taken, &left.name).cmp(&(right.taken, &right.name))).collect()
}

fn suffix(name: &str) -> Option<i64> { name.trim_end_matches(".zip").rsplit_once('-')?.1.parse().ok() }

impl From<Object<Spec, Status>> for Snapshot {
    fn from(Object { metadata, spec, status, .. }: Object<Spec, Status>) -> Self {
        let Status { creation_time, ready_to_use, size, error } = status.unwrap_or_default();
        let storage = match spec.s3 {
            Some(_) => Storage::Bucket(spec.location),
            None => Storage::Server(NodeName::from(spec.node_name.as_str())),
        };
        let content = match ready_to_use {
            Some(true) => Content::Complete { bytes: size.and_then(|size| size.parse::<ByteSize>().ok()).map(|size| size.as_u64()) },
            Some(false) | None => Content::Failed { reason: error.and_then(|failure| failure.message) },
        };
        let token = metadata.annotations.and_then(|annotations| annotations.get("etcd.k3s.cattle.io/snapshot-token-hash").cloned()).map(TokenHash::from);
        let taken = creation_time.or_else(|| metadata.creation_timestamp.and_then(|created| Timestamp::new(created.0.as_second(), created.0.subsec_nanosecond()).ok())).unwrap_or_default();
        Self { name: spec.snapshot_name, taken, token, files: vec![File { storage, content }] }
    }
}

// --- [CREATION]

impl Members<'_> {
    pub async fn take_snapshot(&self, name: &str) -> Result<Snapshot, K3sError> {
        const SAVE: &str = r#"date +%s && "$1" etcd-snapshot save --name "$2" >&2"#;
        let cluster = self.connect().await?;
        let control_plane = self.observe().await?.control_plane.ok();
        let mut voters = control_plane.iter().flat_map(|control_plane| &control_plane.voters).filter(|(_, voter)| voter.is_ready);
        let (node, server) = voters.find_map(|(node, _)| self.machines.get_key_value(node)).ok_or(K3sError::NoServer)?;
        let (prefix, storage, server) = (format!("{name}-{node}-"), Storage::Server(node.clone()), server.current().await?.root());
        let begun = server.exec(shell(SAVE).args([BINARY, name])).await?;
        let begun = str::from_utf8(begun.trim_ascii()).ok().and_then(|seconds| seconds.parse::<i64>().ok()).ok_or_else(|| server.malformed("time", None))?;
        let is_taken = |snapshot: &Snapshot| snapshot.name.starts_with(&prefix) && suffix(&snapshot.name).is_some_and(|taken| taken >= begun);
        let deadline = Instant::now() + self.policy.answer;
        loop {
            match list(&cluster).await?.into_iter().rfind(|snapshot| is_taken(snapshot) && snapshot.files.iter().any(|file| file.storage == storage)) {
                Some(snapshot) if snapshot.complete().next().is_some() => break Ok(snapshot),
                None if Instant::now() < deadline => sleep(PAUSE).await,
                taken => break Err(K3sError::NoSnapshot { node: node.clone(), reason: taken.as_ref().and_then(Snapshot::failure).cloned() }),
            }
        }
    }
}

// --- [INTEGRITY]

pub(crate) async fn check(server: &Machine, name: &str, token: &Token) -> Result<Integrity, K3sError> {
    const CHECK: &str = r#"
        test -f "$1" || { echo absent; exit; }
        digest=$(content "$1" | head -c -32 | sha256sum)
        test "${digest%% *}" = "$(content "$1" | tail -c 32 | od -An -v -tx1 | tr -d ' \n')" && echo whole || echo damaged
        content "$1" | records || :"#;
    let printed = server.root().exec(shell(&format!("{CONTENT}\n{RECORDS}\n{CHECK}")).args([format!("{SNAPSHOTS}/{name}")])).await?;
    let (word, records) = printed.split_at(printed.iter().position(|byte| *byte == b'\n').unwrap_or(printed.len()));
    let integrity = str::from_utf8(word).ok().and_then(|word| word.parse::<Integrity>().ok()).ok_or_else(|| server.malformed(format!("state of snapshot `{name}`"), None))?;
    let opens = BootstrapKey::newest(records.trim_ascii_start()).is_some_and(|key| key.token == token.hash());
    Ok(if integrity == Integrity::Whole && !opens { Integrity::Damaged } else { integrity })
}

impl ObjectStorage {
    pub(crate) fn address(&self, name: &str) -> String { format!("s3://{}/{}", self.bucket, self.key(name)) }

    fn key(&self, name: &str) -> String { Path::new(&self.folder).join(name).display().to_string() }

    pub(crate) async fn fetch(&self, server: &Machine, name: &str, within: Duration) -> Result<(), K3sError> {
        const FETCH: &str = r#"
            partial=$2/$3.part
            authority=$(mktemp) && trap 'rm -f "$authority" "$partial"' EXIT || exit
            mkdir -p "$1" && umask 077 && mkdir -p "$2" && printf '%s' "$5" >"$authority" || exit
            curl --config - --fail --silent --show-error --retry 3 --max-time "$4" ${5:+--cacert "$authority"} --output "$partial" && mv "$partial" "$2/$3""#;
        let login = AccessKey { id: &self.access_key, secret: self.secret_key.expose_secret(), session_token: None };
        let storage = zirbana_object_storage::ObjectStorage::from_url(&self.endpoint.to_string(), &self.region, login);
        let signed = storage.signed_address(&self.bucket, &self.key(name), within).await;
        let (address, headers) = signed.map_err(|source| K3sError::Unsigned { name: name.to_owned(), source: source.into() })?;
        let settings = format!("url = \"{address}\"\n{}", headers.iter().format_with("", |(header, value), line| line(&format_args!("header = \"{header}: {value}\"\n"))));
        let (server, limit) = (server.root(), within.as_secs().max(1).to_string());
        server.ensure_program("curl", "curl", within).await?;
        let command = shell(FETCH).args([DATA, SNAPSHOTS, name, &limit, self.authority.as_deref().unwrap_or_default()]);
        Ok(server.open(command).await?.success(settings.as_bytes()).await.map(drop)?)
    }
}

// --- [EXPIRY]

impl Members<'_> {
    pub async fn expire_snapshots(&self, is_needed: impl Fn(&Snapshot) -> bool) -> Result<Expiry, K3sError> {
        let cluster = self.connect().await?;
        let snapshots = list(&cluster).await?;
        let newest = snapshots.iter().rfind(|snapshot| snapshot.complete().next().is_some()).map(|snapshot| &snapshot.name);
        let server = self.topology.servers.keys().find(|node| self.machines.contains_key(*node));
        let unneeded = snapshots.iter().filter(|snapshot| Some(&snapshot.name) != newest && !is_needed(snapshot)).filter_map(|snapshot| {
            let holder = snapshot.files.iter().find_map(|file| match &file.storage {
                Storage::Server(node) => Some(node).filter(|node| self.machines.contains_key(*node)),
                Storage::Bucket(_) => None,
            });
            Some((holder.or(server)?, snapshot.name.as_str()))
        });
        let deletions = unneeded.into_group_map().into_iter().map(async |(node, names)| self.delete(node, names).await.err().map(|failure| (node.clone(), failure)));
        let failed = join_all(deletions).await.into_iter().flatten().collect();
        let left = list(&cluster).await?.into_iter().map(|snapshot| snapshot.name).collect::<BTreeSet<_>>();
        Ok(Expiry { expired: snapshots.into_iter().filter(|snapshot| !left.contains(&snapshot.name)).collect(), failed })
    }

    async fn delete(&self, node: &NodeName, names: Vec<&str>) -> Result<(), K3sError> {
        let command = [BINARY, "etcd-snapshot", "delete"].into_iter().chain(names);
        Ok(self.reach(node).await?.root().exec(command).await.map(drop)?)
    }
}
