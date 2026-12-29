use core::net::{IpAddr, SocketAddr};
use core::{num::NonZero, time::Duration};
use std::collections::{BTreeMap, BTreeSet};

use async_trait::async_trait;
use bollard::models::{ContainerInspectResponse, ExecConfig};
use futures::{StreamExt, TryStreamExt, stream};
use http::StatusCode;
use zirbana_docker::containers::exec::Limits;
use zirbana_docker::containers::files::{FileOwner, FileUpdate, Upload};
use zirbana_docker::containers::{id_of, is_running, temporary};
use zirbana_docker::{Docker, DockerError, Namespace, networks};

use super::{Endpoint, HealthRequest, Host, Proxy, RouteError};

// --- [VALUES] --------------------------------------------------------------------------

const ROOT: FileOwner = FileOwner::Ids(0, 0);

const SHORT_ID: usize = 12;

// --- [TYPES] ---------------------------------------------------------------------------

#[derive(Debug, Clone)]
pub struct Container<'docker> {
    pub docker: &'docker Docker,
    pub namespace: Namespace,
    pub id: String,
    pub concurrency: NonZero<usize>,
}

impl Container<'_> {
    #[must_use]
    pub fn endpoint(backend: &ContainerInspectResponse, network: &str, port: NonZero<u16>) -> Option<Endpoint> {
        let attached = backend.network_settings.as_ref()?.networks.as_ref()?.get(network)?;
        let id = id_of(backend).ok()?;
        let short = attached.dns_names.as_ref()?.iter().find(|name| name.len() == SHORT_ID && id.starts_with(name.as_str()))?;
        Some(Endpoint::Name { host: format!("{short}.{network}"), port })
    }

    async fn ask(helper: &temporary::Container, request: &HealthRequest) -> Result<Result<StatusCode, String>, DockerError> {
        const STARTS_WITHIN: Duration = Duration::from_secs(3);
        let limit = request.timeout.as_secs_f64().to_string();
        let options = ["curl", "--noproxy", "*", "--globoff", "--path-as-is", "--silent", "--show-error", "--output", "/dev/null", "--write-out", "%{http_code}", "--max-time", &limit];
        let header = request.hostname.as_ref().map(|hostname| ["--header".to_owned(), format!("Host: {hostname}")]);
        let command = options.map(str::to_owned).into_iter().chain(header.into_iter().flatten()).chain([request.url()]).collect();
        let answer = helper.run(command, Limits { within: request.timeout.saturating_add(STARTS_WITHIN), .. }).await?;
        Ok(match answer.success(|| "curl".to_owned()) {
            Ok(status) => StatusCode::from_bytes(&status).map_err(|error| error.to_string()),
            Err(failure) => Err(failure.to_string()),
        })
    }
}

#[async_trait]
impl Host for Container<'_> {
    type Error = RouteError;

    async fn read(&self, path: &str) -> Result<Option<Vec<u8>>, RouteError> { Ok(self.docker.read_file(&self.namespace, &self.id, path, Limits { .. }).await?) }

    async fn write(&self, files: &BTreeMap<String, Option<Vec<u8>>>) -> Result<(), RouteError> {
        let removed = files.iter().filter(|(_, contents)| contents.is_none()).map(|(path, _)| path.clone()).collect();
        let uploads = files.iter().filter_map(|(path, contents)| Some(Upload { path: path.clone(), owner: ROOT, bytes: contents.clone()?.into(), .. })).collect();
        Ok(self.docker.update_files(&self.namespace, &self.id, &FileUpdate { uploads, removed }).await?)
    }

    async fn get(&self, url: &str) -> Result<Vec<u8>, RouteError> {
        let command = ["wget", "-qO", "-", url].map(str::to_owned).into();
        Ok(self.docker.output(&self.id, ExecConfig { cmd: Some(command), ..ExecConfig::default() }).await?)
    }

    async fn check(&self, requests: &[HealthRequest]) -> Result<Vec<Result<StatusCode, String>>, RouteError> {
        let helper = temporary::Container::in_network(self.docker, &self.namespace, format!("container:{}", self.id)).await?;
        let asking = requests.iter().map(|request| Self::ask(&helper, request)).collect::<Vec<_>>();
        let answers = stream::iter(asking).buffered(self.concurrency.get()).try_collect::<Vec<_>>().await;
        let closed = helper.close().await;
        Ok(answers.and_then(|answers| closed.map(|()| answers))?)
    }

    async fn resolve(&self, host: &str, port: NonZero<u16>) -> Result<BTreeSet<SocketAddr>, RouteError> {
        let is_id = |name: &str| name.len() == SHORT_ID && name.bytes().all(|byte| byte.is_ascii_hexdigit());
        let addresses = match host.split_once('.').filter(|(container, _)| is_id(container)) {
            Some((container, network)) => {
                let backend = self.docker.container(container).await?.filter(is_running);
                backend.iter().flat_map(|backend| networks::addresses(backend, network)).collect::<BTreeSet<IpAddr>>()
            }
            None => {
                let command = ["sh", "-c", r#"getent ahosts "$1" || [ $? = 2 ]"#, "sh", host].map(str::to_owned).into();
                let answer = self.docker.output(&self.id, ExecConfig { cmd: Some(command), ..ExecConfig::default() }).await?;
                String::from_utf8_lossy(&answer).lines().filter_map(|line| line.split_ascii_whitespace().next()?.parse().ok()).collect()
            }
        };
        Ok(addresses.into_iter().map(|ip| (ip, port.get()).into()).collect())
    }

    async fn peers(&self) -> Result<BTreeSet<SocketAddr>, RouteError> {
        let proxy = self.docker.container(&self.id).await?.and_then(|proxy| proxy.state);
        match proxy.and_then(|state| state.running) {
            Some(true) => Ok(self.docker.tcp_peers(&self.id).await?),
            Some(false) | None => Ok(BTreeSet::new()),
        }
    }

    async fn log(&self) -> Result<Vec<u8>, RouteError> {
        let limits = Limits { within: Duration::from_mins(1), bytes: 1 << 20, .. };
        Ok(self.docker.tail_logs(&self.id, 1_000, limits).await?.into_bytes())
    }
}

// --- [OPERATIONS] ----------------------------------------------------------------------

impl Proxy<Container<'_>> {
    pub async fn import_account(&self, account: &[u8]) -> Result<(), RouteError> {
        let upload = Upload { path: self.account_path(), owner: ROOT, bytes: account.to_vec().into(), .. };
        Ok(self.host.docker.restart_with(&self.host.id, vec![upload]).await?)
    }
}
