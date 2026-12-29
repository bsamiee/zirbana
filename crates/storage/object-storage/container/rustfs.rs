use core::{iter, time::Duration};

use nonempty_collections::nev;
use uuid::Uuid;
use zirbana_accounts::aws_sdk::AccessKey;
use zirbana_docker::DockerError;
use zirbana_docker::containers::exec::Limits;
use zirbana_docker::containers::files::{FileOwner, Upload, UploadChange};

use super::{ADMINISTRATOR, Container, ContainerError, DATA, ServerConfig, Startup};
use crate::tenants::Server;
use crate::tenants::rustfs::rotate_service_account;

// --- [VALUES] --------------------------------------------------------------------------

pub(super) const ENCRYPTION_KEY: &str = "RUSTFS_SSE_S3_MASTER_KEY";

const ROOT_PASSWORD: &str = "/etc/rustfs/root-password";

// --- [OPERATIONS] ----------------------------------------------------------------------

pub(super) fn startup(config: &ServerConfig<'_>) -> Startup {
    let server = [
        ("RUSTFS_ACCESS_KEY", ADMINISTRATOR.to_owned()),
        ("RUSTFS_SECRET_KEY_FILE", ROOT_PASSWORD.to_owned()),
        ("RUSTFS_VOLUMES", DATA.to_owned()),
        ("RUSTFS_ADDRESS", format!(":{}", config.port)),
        ("RUSTFS_CONSOLE_ENABLE", "false".to_owned()),
        ("RUSTFS_CHECK_UPDATE", "false".to_owned()),
        ("RUSTFS_OBS_LOG_DIRECTORY", String::new()),
        ("RUSTFS_HTTP_GRACEFUL_SHUTDOWN_TIMEOUT", (config.stop_timeout.as_secs() / 2).to_string()),
    ];
    let settings = config.settings.iter().map(|(variable, value)| (variable.as_str(), value.clone()));
    let encryption = (ENCRYPTION_KEY.to_owned(), config.encryption_key.clone());
    Startup {
        command: nev!["rustfs".to_owned()],
        environment: iter::chain([encryption], server.into_iter().chain(settings).map(|(variable, value)| (variable.to_owned(), value.into()))).collect(),
        uploads: vec![Upload { path: ROOT_PASSWORD.to_owned(), bytes: Uuid::new_v4().simple().to_string().into_bytes().into(), owner: FileOwner::Ids(10_001, 0), on_change: UploadChange::Keep, .. }],
    }
}

pub(super) async fn root_password(container: &Container<'_>) -> Result<String, DockerError> {
    let file = container.docker.read_file(container.namespace, container.name, ROOT_PASSWORD, Limits { .. }).await?.filter(|file| !file.is_empty());
    let file = file.ok_or_else(|| container.missing("root password"))?;
    String::from_utf8(file).map_err(|source| DockerError::Malformed { subject: format!("{ROOT_PASSWORD} of container {}", container.name), source: source.into() })
}

pub(super) async fn rotate_administrator(container: &Container<'_>, active: AccessKey<'_>, retired: Option<&str>, timeout: Duration) -> Result<(), ContainerError> {
    let password = root_password(container).await?;
    let root = AccessKey { id: ADMINISTRATOR, secret: &password, session_token: None };
    let rotating = async |server: Server| Ok::<_, ContainerError>(rotate_service_account(server.storage(), root.id, active, retired).await?);
    container.connected(root, timeout, rotating).await
}
