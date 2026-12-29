use core::iter;
use std::borrow::Cow;

use nonempty_collections::{IntoNonEmptyIterator, NonEmptyArrayExt, NonEmptyIterator};
use secrecy::SecretString;
use serde::{Deserialize, Serialize};
use zirbana_accounts::aws_sdk::AccessKey;
use zirbana_docker::DockerError;
use zirbana_docker::containers::files::{FileOwner, FileUpdate, Upload, UploadChange};
use zirbana_docker::containers::{Signal, exec::Limits};

use super::{ADMINISTRATOR, Container, DATA, ServerConfig, Startup, Storage};

// --- [VALUES] --------------------------------------------------------------------------

pub(super) const ENCRYPTION_KEY: &str = "WEED_S3_SSE_KEY";

const ADMINISTRATORS: &str = "/etc/seaweedfs/administrators.json";

// --- [TYPES] ---------------------------------------------------------------------------

#[derive(Serialize, Deserialize)]
struct Configuration<'file> {
    identities: Vec<Identity<'file>>,
}

#[derive(Serialize, Deserialize)]
struct Identity<'file> {
    name: Cow<'file, str>,
    actions: Vec<Cow<'file, str>>,
    credentials: Vec<Credential<'file>>,
}

#[derive(Serialize, Deserialize)]
struct Credential<'file> {
    #[serde(rename = "accessKey")]
    id: Cow<'file, str>,
    #[serde(rename = "secretKey")]
    secret: Cow<'file, str>,
}

// --- [OPERATIONS] ----------------------------------------------------------------------

pub(super) fn startup(config: &ServerConfig<'_>) -> Startup {
    let server = [
        "mini",
        &format!("-dir={DATA}"),
        "-ip=127.0.0.1",
        &format!("-s3.port={}", config.port),
        &format!("-s3.config={ADMINISTRATORS}"),
        "-master.telemetry=false",
        "-webdav=false",
        "-admin.ui=false",
        "-admin.port.legacy=0",
        "-s3.port.iceberg=0",
        "-s3.port.lance=0",
        "-s3.autoCreateBucket=false",
        "-s3.allowedOrigins=",
        "-s3.iam.readOnly=false",
    ]
    .map(str::to_owned);
    let volumes = match config.storage {
        Storage::Durable => None,
        Storage::Disposable => Some("-master.volumeSizeLimitMB=64".to_owned()),
    };
    let settings = config.settings.iter().map(|(name, value)| format!("-{name}={value}"));
    let memory = config.memory.map(|bytes| ("GOMEMLIMIT", bytes.to_string().into()));
    Startup {
        command: server.into_nonempty_vec().into_nonempty_iter().chain(volumes).chain(settings).collect(),
        environment: iter::chain([(ENCRYPTION_KEY, config.encryption_key.clone())], memory).map(|(variable, value)| (variable.to_owned(), value)).collect(),
        uploads: vec![administrators(config.administrator, config.former_administrator)],
    }
}

// --- [ADMINISTRATORS]

fn administrators<'key>(active: AccessKey<'key>, former: Option<AccessKey<'key>>) -> Upload {
    let credentials = iter::chain([active], former).map(|key| Credential { id: key.id.into(), secret: key.secret.into() }).collect();
    let configuration = Configuration { identities: vec![Identity { name: ADMINISTRATOR.into(), actions: vec!["Admin".into()], credentials }] };
    let contents = serde_json::json!(configuration).to_string();
    Upload { path: ADMINISTRATORS.to_owned(), owner: FileOwner::Ids(1000, 0), bytes: contents.into_bytes().into(), on_change: UploadChange::Keep, .. }
}

pub(super) async fn administrator(container: &Container<'_>) -> Result<(String, SecretString), DockerError> {
    let missing = || container.missing("administrator");
    let file = container.docker.read_file(container.namespace, container.name, ADMINISTRATORS, Limits { .. }).await?.ok_or_else(missing)?;
    let mut decoder = serde_json::Deserializer::from_slice(&file);
    let configuration: Configuration<'_> =
        serde_path_to_error::deserialize(&mut decoder).map_err(|source| DockerError::Malformed { subject: format!("{ADMINISTRATORS} of container {}", container.name), source: source.into() })?;
    let mut credentials = configuration.identities.into_iter().filter(|identity| identity.name == ADMINISTRATOR).flat_map(|identity| identity.credentials);
    let active = credentials.next().ok_or_else(missing)?;
    Ok((active.id.into_owned(), active.secret.into_owned().into()))
}

pub(super) async fn replace_administrators(container: &Container<'_>, active: AccessKey<'_>, former: Option<AccessKey<'_>>) -> Result<(), DockerError> {
    let Container { docker, namespace, name, .. } = *container;
    docker.update_files(namespace, name, &FileUpdate { uploads: vec![administrators(active, former)], .. }).await?;
    docker.signal(name, Signal::Hup).await
}
