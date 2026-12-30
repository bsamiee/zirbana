use nonempty_collections::nev;
use secrecy::ExposeSecret;
use uuid::Uuid;
use zirbana_accounts::{Deadline, aws_sdk::AccessKey};
use zirbana_docker::DockerError;
use zirbana_docker::containers::exec::Limits;
use zirbana_docker::containers::files::{FileOwner, Upload, UploadChange};

use super::{ADMINISTRATOR, Container, ContainerError, Credentials, DATA, Former, ServerConfig, Startup};
use crate::servers::Server;

// --- [VALUES] --------------------------------------------------------------------------

const ENCRYPTION_KEY: &str = "RUSTFS_SSE_S3_MASTER_KEY";

const ROOT_PASSWORD: &str = "/etc/rustfs/root-password";

// --- [OPERATIONS] ----------------------------------------------------------------------

pub(super) fn startup(config: &ServerConfig<'_>) -> Result<Startup, ContainerError> {
    let variables = config.settings([
        ("RUSTFS_ACCESS_KEY", ADMINISTRATOR.to_owned()),
        ("RUSTFS_SECRET_KEY_FILE", ROOT_PASSWORD.to_owned()),
        (ENCRYPTION_KEY, config.encryption_key.expose_secret().to_owned()),
        ("RUSTFS_VOLUMES", DATA.to_owned()),
        ("RUSTFS_ADDRESS", format!(":{}", config.port)),
        ("RUSTFS_CONSOLE_ENABLE", false.to_string()),
        ("RUSTFS_CHECK_UPDATE", false.to_string()),
        ("RUSTFS_OBS_LOG_DIRECTORY", String::new()),
        ("RUSTFS_HTTP_GRACEFUL_SHUTDOWN_TIMEOUT", (config.stop_timeout.as_secs() / 2).to_string()),
    ])?;
    let password = Uuid::new_v4().simple().to_string().into_bytes();
    Ok(Startup {
        command: nev!["rustfs".to_owned()],
        environment: variables.map(|(variable, value)| (variable.to_owned(), value.into())).collect(),
        uploads: vec![Upload { path: ROOT_PASSWORD.to_owned(), bytes: password.into(), owner: FileOwner::Ids(10_001, 0), on_change: UploadChange::Keep, .. }],
    })
}

async fn root_password(container: &Container<'_>) -> Result<String, DockerError> {
    let file = container.docker.read_file(container.namespace, container.name, ROOT_PASSWORD, Limits { .. }).await?.filter(|file| !file.is_empty());
    let file = file.ok_or_else(|| container.missing("root password"))?;
    String::from_utf8(file).map_err(|source| DockerError::Malformed { subject: format!("{ROOT_PASSWORD} of container {}", container.name), source: source.into() })
}

pub(super) async fn credentials(container: &Container<'_>) -> Result<Credentials, ContainerError> {
    root_password(container).await?;
    let encryption_key = container.variable(ENCRYPTION_KEY).await?.ok_or_else(|| container.missing("encryption key"))?;
    Ok(Credentials { encryption_key, administrator: None })
}

pub(super) async fn change_administrator(container: &Container<'_>, active: AccessKey<'_>, former: Option<Former<'_>>, deadline: Deadline) -> Result<(), ContainerError> {
    let password = root_password(container).await?;
    let root = AccessKey { id: ADMINISTRATOR, secret: &password, session_token: None };
    let overlapping = match former {
        Some(Former::Overlapping(former)) => Some(former),
        Some(Former::Retired(_)) | None => None,
    };
    container.connected(root, deadline.left(), async |server: Server| Ok::<_, ContainerError>(server.rotate_administrator(root.id, active, overlapping).await?)).await
}
