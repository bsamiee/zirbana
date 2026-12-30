use core::{iter, net::Ipv4Addr, num::NonZero};
use std::borrow::Cow;

use nonempty_collections::{IntoNonEmptyIterator, NonEmptyIterator, nev};
use serde::{Deserialize, Serialize};
use zirbana_accounts::{Deadline, aws_sdk::AccessKey};
use zirbana_docker::DockerError;
use zirbana_docker::containers::files::{FileOwner, FileUpdate, Upload, UploadChange};
use zirbana_docker::containers::{Signal, exec::Limits};

use super::{ADMINISTRATOR, Container, ContainerError, Credentials, DATA, Former, ServerConfig, Startup, Storage};

// --- [VALUES] --------------------------------------------------------------------------

const ENCRYPTION_KEY: &str = "WEED_S3_SSE_KEY";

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

pub(super) fn startup(config: &ServerConfig<'_>, administrator: AccessKey<'_>, former: Option<AccessKey<'_>>, memory_target: Option<NonZero<u64>>) -> Result<Startup, ContainerError> {
    let flags = config.settings([
        ("dir", DATA.to_owned()),
        ("ip", Ipv4Addr::LOCALHOST.to_string()),
        ("ip.bind", Ipv4Addr::UNSPECIFIED.to_string()),
        ("s3", true.to_string()),
        ("s3.port", config.port.to_string()),
        ("s3.config", ADMINISTRATORS.to_owned()),
        ("master.telemetry", false.to_string()),
        ("webdav", false.to_string()),
        ("admin.ui", false.to_string()),
        ("admin.port.legacy", "0".to_owned()),
        ("s3.port.iceberg", "0".to_owned()),
        ("s3.port.lance", "0".to_owned()),
        ("mq.broker", false.to_string()),
        ("vector", false.to_string()),
        ("s3.autoCreateBucket", false.to_string()),
        ("s3.allowedOrigins", String::new()),
        ("s3.iam.readOnly", false.to_string()),
        ("s3.iam.selfServiceRequiresGrant", true.to_string()),
    ])?;
    let volumes = match &config.storage {
        Storage::Durable { .. } => None,
        Storage::Disposable => Some(("master.volumeSizeLimitMB", "64".to_owned())),
    };
    let flags = volumes.into_iter().chain(flags).map(|(name, value)| format!("-{name}={value}"));
    let memory = memory_target.map(|bytes| ("GOMEMLIMIT", bytes.to_string().into()));
    Ok(Startup {
        command: nev!["mini".to_owned()].into_nonempty_iter().chain(flags).collect(),
        environment: iter::chain([(ENCRYPTION_KEY, config.encryption_key.clone())], memory).map(|(variable, value)| (variable.to_owned(), value)).collect(),
        uploads: vec![administrators(configuration(administrator, former))],
    })
}

fn configuration<'key>(active: AccessKey<'key>, former: Option<AccessKey<'key>>) -> Vec<u8> {
    let credentials = iter::chain([active], former).map(|key| Credential { id: key.id.into(), secret: key.secret.into() }).collect();
    let configuration = Configuration { identities: vec![Identity { name: ADMINISTRATOR.into(), actions: vec!["Admin".into()], credentials }] };
    serde_json::json!(configuration).to_string().into_bytes()
}

fn administrators(configuration: Vec<u8>) -> Upload { Upload { path: ADMINISTRATORS.to_owned(), owner: FileOwner::Ids(1000, 0), bytes: configuration.into(), on_change: UploadChange::Keep, .. } }

async fn read_administrators(container: &Container<'_>) -> Result<Option<Vec<u8>>, DockerError> { container.docker.read_file(container.namespace, container.name, ADMINISTRATORS, Limits { .. }).await }

pub(super) async fn credentials(container: &Container<'_>) -> Result<Credentials, ContainerError> {
    let missing = || container.missing("administrator");
    let file = read_administrators(container).await?.ok_or_else(missing)?;
    let mut decoder = serde_json::Deserializer::from_slice(&file);
    let configuration: Configuration<'_> =
        serde_path_to_error::deserialize(&mut decoder).map_err(|source| DockerError::Malformed { subject: format!("{ADMINISTRATORS} of container {}", container.name), source: source.into() })?;
    let mut keys = configuration.identities.into_iter().filter(|identity| identity.name == ADMINISTRATOR).flat_map(|identity| identity.credentials);
    let Credential { id, secret } = keys.next().ok_or_else(missing)?;
    let encryption_key = container.variable(ENCRYPTION_KEY).await?.ok_or_else(|| container.missing("encryption key"))?;
    Ok(Credentials { encryption_key, administrator: Some((id.into_owned(), secret.into_owned().into())) })
}

pub(super) async fn change_administrator(container: &Container<'_>, active: AccessKey<'_>, former: Option<Former<'_>>, deadline: Deadline) -> Result<(), ContainerError> {
    let Container { docker, namespace, name, .. } = *container;
    let reload = async |configuration: Vec<u8>| {
        docker.update_files(namespace, name, &FileUpdate { uploads: vec![administrators(configuration)], .. }).await?;
        docker.signal(namespace, name, Signal::Hup).await?;
        container.settled(deadline, async || container.accepts(active, deadline).await).await
    };
    let desired = configuration(active, if let Some(Former::Overlapping(former)) = former { Some(former) } else { None });
    let is_current = async || {
        let is_former_settled = match former {
            Some(Former::Overlapping(former)) => container.accepts(former, deadline).await?,
            Some(Former::Retired(former)) => !container.accepts(former, deadline).await?,
            None => true,
        };
        Ok::<_, ContainerError>(is_former_settled && read_administrators(container).await?.as_ref() == Some(&desired))
    };
    match (container.accepts(active, deadline).await?, former) {
        (true, _) if is_current().await? => Ok(()),
        (false, Some(Former::Retired(former))) => {
            reload(configuration(active, Some(former))).await?;
            reload(desired.clone()).await
        }
        _ => reload(desired.clone()).await,
    }
}
