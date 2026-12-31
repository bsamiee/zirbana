use core::{num::NonZero, time::Duration};
use std::collections::{BTreeMap, BTreeSet};
use std::error::Report;

use async_trait::async_trait;
use bollard::models::ExecConfig;
use futures::{StreamExt, TryStreamExt, stream};
use http::StatusCode;
use jiff::Timestamp;
use secrecy::SecretSlice;
use tokio::time::timeout;
use zirbana_docker::containers::exec::Limits;
use zirbana_docker::containers::files::{FileOwner, FileUpdate, Upload};
use zirbana_docker::containers::{self, temporary};
use zirbana_docker::{DockerError, ProjectClient};
use zirbana_service_manager::grpc_health;

use super::certificates::require_provable;
use super::startup::Startup;
use super::{Certificate, CertificateName, Check, Endpoint, HealthRequest, Host, Protocol, Proxy, RouteError, SubjectName};

// --- [VALUES] --------------------------------------------------------------------------

const ROOT: FileOwner = FileOwner::Ids(0, 0);

const SHORT_ID: usize = 12;

// --- [TYPES] ---------------------------------------------------------------------------

#[derive(Debug, Clone)]
pub struct Container {
    pub docker: ProjectClient,
    pub id: String,
}

impl Container {
    pub fn endpoint(backend: &containers::Container, network: &str, port: NonZero<u16>) -> Option<Endpoint> {
        let attached = backend.inspection.network_settings.as_ref()?.networks.as_ref()?.get(network)?;
        let short = attached.dns_names.as_ref()?.iter().find(|name| name.len() == SHORT_ID && backend.id.starts_with(name.as_str()))?;
        Some(Endpoint::Name { host: format!("{short}.{network}"), port })
    }

    async fn ask(&self, helper: &temporary::Container, HealthRequest { hostname, endpoint, protocol, probe }: &HealthRequest) -> Result<Result<StatusCode, String>, DockerError> {
        const STARTS_WITHIN: Duration = Duration::from_secs(3);
        let within = probe.timeout.saturating_add(STARTS_WITHIN);
        let (host, port) = match endpoint {
            Endpoint::Socket(address) => (address.ip().to_string(), address.port().to_string()),
            Endpoint::Name { host, port } => (host.clone(), port.to_string()),
        };
        match &probe.check {
            Check::Http { path, .. } => {
                let options = ["curl", "--noproxy", "*", "--globoff", "--path-as-is", "--silent", "--show-error", "--output", "/dev/null", "--write-out", "%{http_code}"];
                let version = match protocol {
                    Protocol::Http1 => "--http1.1",
                    Protocol::Http2 => "--http2-prior-knowledge",
                };
                let limits = [version.to_owned(), "--max-time".to_owned(), probe.timeout.as_secs_f64().to_string()];
                let header = hostname.iter().flat_map(|hostname| ["--header".to_owned(), format!("Host: {hostname}")]);
                let command = options.map(str::to_owned).into_iter().chain(limits).chain(header).chain([format!("http://{endpoint}{path}")]).collect();
                Ok(Self::run(helper, command, within).await?.and_then(|status| StatusCode::from_bytes(&status).map_err(|error| error.to_string())))
            }
            Check::Connection => {
                let seconds = probe.timeout.as_millis().div_ceil(1_000).to_string();
                let command = ["nc", "-z", "-w", &seconds, &host, &port].map(str::to_owned).into();
                Ok(Self::run(helper, command, within).await?.map(|_| StatusCode::OK))
            }
            Check::Grpc { service } => {
                let command = ["nc", &host, &port].map(str::to_owned);
                let served = match (self.serves(helper, &command, "", within).await?, service) {
                    (Ok(()), Some(service)) => self.serves(helper, &command, service, within).await?,
                    (served, _) => served,
                };
                Ok(served.map(|()| StatusCode::OK))
            }
        }
    }

    async fn serves(&self, helper: &temporary::Container, command: &[String], service: &str, within: Duration) -> Result<Result<(), String>, DockerError> {
        let dialed = self.docker.attach_exec(helper.id(), ExecConfig { attach_stdin: Some(true), cmd: Some(command.to_vec()), ..ExecConfig::default() }).await?;
        let answer = timeout(within, grpc_health(dialed.into_stream(), Some(service))).await;
        Ok(answer.map_or_else(|_| Err(format!("its health service gave no answer within {within:?}")), |served| served.map_err(|error| Report::new(error).to_string())))
    }

    async fn run(helper: &temporary::Container, command: Vec<String>, within: Duration) -> Result<Result<Vec<u8>, String>, DockerError> {
        let program = command.first().cloned().unwrap_or_default();
        let output = helper.run(command, Limits { within, .. }).await?;
        Ok(output.success(program).map_err(|failure| failure.to_string()))
    }
}

#[async_trait]
impl Host for Container {
    async fn read(&self, path: &str) -> Result<Option<Vec<u8>>, RouteError> { Ok(self.docker.read_file(&self.id, path, Limits { .. }).await?) }

    async fn write(&self, files: &BTreeMap<String, Option<SecretSlice<u8>>>) -> Result<(), RouteError> {
        let removed = files.iter().filter(|(_, contents)| contents.is_none()).map(|(path, _)| path.clone()).collect();
        let uploads = files.iter().filter_map(|(path, contents)| Some(Upload { path: path.clone(), owner: ROOT, bytes: contents.clone()?, .. })).collect();
        Ok(self.docker.update_files(&self.id, &FileUpdate { uploads, removed, .. }).await?)
    }

    async fn get(&self, url: &str) -> Result<Vec<u8>, RouteError> {
        let command = ["wget", "-qO", "-", url].map(str::to_owned).into();
        Ok(self.docker.output(&self.id, ExecConfig { cmd: Some(command), ..ExecConfig::default() }).await?)
    }

    async fn check(&self, requests: &[HealthRequest]) -> Result<Vec<Result<StatusCode, String>>, RouteError> {
        let helper = temporary::Container::in_network(&self.docker, format!("container:{}", self.id)).await?;
        let asking = requests.iter().map(|request| self.ask(&helper, request)).collect::<Vec<_>>();
        let answers = stream::iter(asking).buffered(self.docker.concurrency.get()).try_collect::<Vec<_>>().await;
        let closed = helper.close().await;
        Ok(answers.and_then(|answers| closed.map(|()| answers))?)
    }

    async fn log(&self) -> Result<Vec<u8>, RouteError> {
        let limits = Limits { within: Duration::from_mins(1), bytes: 1 << 20, .. };
        Ok(self.docker.tail_logs(&self.id, 1_000, limits).await?.into_bytes())
    }
}

// --- [OPERATIONS] ----------------------------------------------------------------------

impl Proxy<Container> {
    pub async fn import_account(&self, account: &SecretSlice<u8>) -> Result<(), RouteError> { self.restart_with([(self.account_path(), account.clone())]).await }

    async fn restart_with(&self, files: impl IntoIterator<Item = (String, SecretSlice<u8>)>) -> Result<(), RouteError> {
        let uploads = files.into_iter().map(|(path, bytes)| Upload { path, owner: ROOT, bytes, .. }).collect();
        Ok(self.host.docker.restart_with(&self.host.id, uploads).await?)
    }

    pub async fn move_certificates(&self, to_files: &[(CertificateName<'_>, &Certificate)], to_resolver: &[(CertificateName<'_>, &Certificate)], within: Duration) -> Result<(), RouteError> {
        let (current, now) = (self.certificates().await?, Timestamp::now());
        let joining = to_resolver.iter().map(|(_, certificate)| *certificate).filter(|certificate| certificate.validity.contains(&now)).collect::<Vec<_>>();
        let names = joining.iter().flat_map(|certificate| &certificate.names).collect::<BTreeSet<_>>();
        let is_filed = |name: &SubjectName| to_files.iter().any(|(_, certificate)| certificate.answers_for(name));
        let contested = names.iter().filter(|name| is_filed(name)).map(|name| (*name).clone()).collect::<BTreeSet<_>>();
        contested.is_empty().ok_or(RouteError::Overlapping { names: contested })?;
        names.iter().try_for_each(|name| require_provable(name))?;
        (names.is_empty() || current.loaded.orders_certificates()).ok_or(RouteError::ResolverAbsent)?;

        let files = Startup { directory: &self.directory, entry_points: &[], certificates: to_files, .. }.files();
        self.reassign(&current.ordered().filter(is_filed).collect(), &joining, files, within).await?;
        let (current, left) = (self.certificates().await?, to_resolver.iter().map(|(name, _)| *name).collect::<BTreeSet<_>>());
        self.install_certificates(current.changes(to_files.iter().copied(), |name| left.contains(&name)), within).await
    }

    pub async fn forget_certificates(&self, names: &BTreeSet<SubjectName>, within: Duration) -> Result<(), RouteError> { self.reassign(names, &[], BTreeMap::new(), within).await }

    async fn reassign(&self, leaving: &BTreeSet<SubjectName>, joining: &[&Certificate], files: BTreeMap<String, SecretSlice<u8>>, within: Duration) -> Result<(), RouteError> {
        self.cancel_orders(leaving.iter().filter_map(|name| if let SubjectName::Dns(host) = name { Some(host) } else { None })).await?;
        let Some(account) = self.reassigned(leaving, joining).await? else { return Ok(()) };
        self.restart_with(files.into_iter().chain([(self.account_path(), account)])).await?;
        self.answering(within).await.map(drop)
    }
}
