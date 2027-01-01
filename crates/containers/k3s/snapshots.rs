use core::time::Duration;
use std::path::Path;

use base64::{Engine, engine::general_purpose::STANDARD};
use bytesize::ByteSize;
use itertools::Itertools;
use jiff::Timestamp;
use k8s_openapi::api::storage::v1::VolumeError;
use kube::Api;
use kube::api::ListParams;
use kube::core::{ApiResource, GroupVersionKind, Object};
use secrecy::ExposeSecret;
use serde::de::IgnoredAny;
use serde::{Deserialize, Serialize};
use zirbana_accounts::aws_sdk::AccessKey;
use zirbana_kubernetes::{Cluster, KubernetesError};
use zirbana_machine::Machine;
use zirbana_machine::commands::shell;

use crate::configuration::{NodeName, ObjectStorage, TokenHash};
use crate::errors::K3sError;
use crate::members::{BootstrapKey, DATA, RECORDS, SNAPSHOTS};

// --- [TYPES] ---------------------------------------------------------------------------

#[derive(Debug, Clone, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub enum Storage {
    Server(NodeName),
    Bucket(String),
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct File {
    pub storage: Storage,
    pub bytes: Option<u64>,
    pub failure: Option<String>,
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
    pub fn is_complete(&self) -> bool { self.files.iter().any(|file| file.failure.is_none()) }
}

impl From<Object<Spec, State>> for Snapshot {
    fn from(Object { metadata, spec, status, .. }: Object<Spec, State>) -> Self {
        let State { creation_time, ready_to_use, size, error } = status.unwrap_or_default();
        let storage = match spec.s3 {
            Some(_) => Storage::Bucket(spec.location),
            None => Storage::Server(NodeName::from(spec.node_name.as_str())),
        };
        let bytes = size.and_then(|size| size.parse::<ByteSize>().ok()).map(|size| size.as_u64());
        let failure = (ready_to_use != Some(true)).then(|| error.and_then(|failure| failure.message).unwrap_or_default());
        let token = metadata.annotations.and_then(|annotations| annotations.get("etcd.k3s.cattle.io/snapshot-token-hash").cloned()).map(TokenHash::from);
        let taken = creation_time.or_else(|| metadata.creation_timestamp.and_then(|created| Timestamp::new(created.0.as_second(), created.0.subsec_nanosecond()).ok())).unwrap_or_default();
        Self { name: spec.snapshot_name, taken, token, files: vec![File { storage, bytes, failure }] }
    }
}

// --- [RECOVERY]

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct Recovery {
    pub snapshot: Snapshot,
    pub stage: Stage,
}

impl Recovery {
    pub fn new(snapshot: Snapshot, recorded: Option<&Self>) -> Self {
        let stage = recorded.filter(|recorded| recorded.stage == Stage::Begun || recorded.snapshot.name == snapshot.name).map_or(Stage::Asked, |recorded| recorded.stage);
        Self { snapshot, stage }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub enum Stage {
    Asked,
    Begun,
    Restored,
}

#[derive(Debug, Clone, PartialEq, Eq, derive_more::Display)]
#[display("`{name}`{}", claim.iter().format_with("", |(namespace, claim), output| output(&format_args!(" (claim `{claim}` in `{namespace}`)"))))]
pub struct Volume {
    pub name: String,
    pub claim: Option<(String, String)>,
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
struct State {
    creation_time: Option<Timestamp>,
    ready_to_use: Option<bool>,
    size: Option<String>,
    error: Option<VolumeError>,
}

// --- [OPERATIONS] ----------------------------------------------------------------------

// --- [LISTING]

pub(crate) async fn list(cluster: &Cluster) -> Result<Vec<Snapshot>, K3sError> {
    let kind = ApiResource::from_gvk(&GroupVersionKind::gvk("k3s.cattle.io", "v1", "ETCDSnapshotFile"));
    let files = Api::<Object<Spec, State>>::all_with(cluster.api().clone(), &kind).list(&ListParams::default()).await.map_err(KubernetesError::from)?;
    Ok(joined(files.items.into_iter().map(Snapshot::from)))
}

pub(crate) async fn on_disk(node: &NodeName, server: &Machine, names: &str) -> Result<Vec<Snapshot>, K3sError> {
    const SUBJECT: &str = "list of snapshots";
    const LIST: &str = r#"
        content() {
            case $1 in
                *.zip) test "$(tail -c 22 "$1" | head -c 4 | od -An -tx1 | tr -d ' ')" = 504b0506 && gzip -dc <"$1";;
                *) cat "$1";;
            esac
        }
        cd "$1" 2>/dev/null || exit 0
        IFS=
        for file in $2; do
            case $file in *.part) continue;; esac
            test -f "$file" || continue
            digest=$(content "$file" 2>/dev/null | head -c -32 | sha256sum)
            stated=$(content "$file" 2>/dev/null | tail -c 32 | od -An -v -tx1 | tr -d ' \n')
            records=$(test "${digest%% *}" = "$stated" && content "$file" | records | base64 -w 0)
            printf '%s\0%s\0%s\0%s\0' "$file" "$(stat -c %s "$file")" "$(stat -c %Y "$file")" "$records"
        done"#;
    let files = server.records::<4>(SUBJECT, shell(&format!("{RECORDS}\n{LIST}")).args([SNAPSHOTS, names])).await?;
    let snapshots = files.into_iter().map(|file| {
        let [name, bytes, modified, records] = file.map(String::from_utf8_lossy_owned);
        let taken = suffix(&name).map_or_else(|| modified.parse(), Ok).ok().and_then(|seconds| Timestamp::from_second(seconds).ok())?;
        let token = BootstrapKey::newest(&STANDARD.decode(records.as_bytes()).ok()?).map(|key| key.token);
        let failure = token.is_none().then(|| "the file is damaged".to_owned());
        Some(Snapshot { name, taken, token, files: vec![File { storage: Storage::Server(node.clone()), bytes: bytes.parse().ok(), failure }] })
    });
    snapshots.collect::<Option<Vec<_>>>().ok_or_else(|| server.malformed(SUBJECT, None).into())
}

pub(crate) fn joined(snapshots: impl IntoIterator<Item = Snapshot>) -> Vec<Snapshot> {
    let by_name = snapshots.into_iter().map(|snapshot| (snapshot.name.clone(), snapshot)).into_grouping_map();
    let whole = by_name.reduce(|snapshot, _, other| {
        let files = snapshot.files.into_iter().chain(other.files).unique_by(|file| file.storage.clone()).collect();
        Snapshot { token: snapshot.token.or(other.token), files, ..snapshot }
    });
    whole.into_values().sorted_by(|left, right| (left.taken, &left.name).cmp(&(right.taken, &right.name))).collect()
}

fn suffix(name: &str) -> Option<i64> { name.trim_end_matches(".zip").rsplit_once('-')?.1.parse().ok() }

// --- [TRANSFER]

impl ObjectStorage {
    pub(crate) async fn fetch(&self, server: &Machine, name: &str, within: Duration) -> Result<(), K3sError> {
        const FETCH: &str = r#"
            partial=$2/$3.part
            authority=$(mktemp) && trap 'rm -f "$authority" "$partial"' EXIT || exit
            mkdir -p "$1" && umask 077 && mkdir -p "$2" && printf '%s' "$5" >"$authority" || exit
            curl --config - --fail --silent --show-error --retry 3 --max-time "$4" ${5:+--cacert "$authority"} --output "$partial" && mv "$partial" "$2/$3""#;
        let login = AccessKey { id: &self.access_key, secret: self.secret_key.expose_secret(), session_token: None };
        let signing = async {
            let storage = zirbana_object_storage::Endpoint::new(&self.endpoint.to_string(), &self.region).open(login)?;
            storage.object(&self.bucket, &Path::new(&self.folder).join(name).display().to_string()).signed_address(within).await
        };
        let (address, headers) = signing.await.map_err(|source| K3sError::Unsigned { name: name.to_owned(), source: source.into() })?;
        let settings = format!("url = \"{address}\"\n{}", headers.iter().format_with("", |(header, value), line| line(&format_args!("header = \"{header}: {value}\"\n"))));
        let limit = within.as_secs().max(1).to_string();
        server.ensure_program("curl", "curl", within).await?;
        let command = shell(FETCH).args([DATA, SNAPSHOTS, name, &limit, self.authority.as_deref().unwrap_or_default()]);
        Ok(server.open(command).await?.success(settings.as_bytes()).await.map(drop)?)
    }
}
