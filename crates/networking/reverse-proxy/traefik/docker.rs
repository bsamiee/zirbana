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
use zirbana_docker::{Docker, DockerError, Namespace};
use zirbana_service_manager::grpc_health;

use super::certificates::require_provable;
use super::startup::Startup;
use super::{Certificate, CertificateName, Endpoint, HealthRequest, Host, Protocol, Proxy, Question, RouteError, SubjectName};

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
    pub fn endpoint(backend: &containers::Container, network: &str, port: NonZero<u16>) -> Option<Endpoint> {
        let attached = backend.inspection.network_settings.as_ref()?.networks.as_ref()?.get(network)?;
        let short = attached.dns_names.as_ref()?.iter().find(|name| name.len() == SHORT_ID && backend.id.starts_with(name.as_str()))?;
        Some(Endpoint::Name { host: format!("{short}.{network}"), port })
    }

    async fn ask(&self, helper: &temporary::Container, HealthRequest { endpoint, question, timeout: limit }: &HealthRequest) -> Result<Result<StatusCode, String>, DockerError> {
        const STARTS_WITHIN: Duration = Duration::from_secs(3);
        let within = limit.saturating_add(STARTS_WITHIN);
        let (host, port) = endpoint.parts();
        match question {
            Question::Http { protocol, hostname, path } => {
                let options = ["curl", "--noproxy", "*", "--globoff", "--path-as-is", "--silent", "--show-error", "--output", "/dev/null", "--write-out", "%{http_code}"];
                let version = match protocol {
                    Protocol::Http1 => "--http1.1",
                    Protocol::Http2 => "--http2-prior-knowledge",
                };
                let limits = [version.to_owned(), "--max-time".to_owned(), limit.as_secs_f64().to_string()];
                let header = hostname.iter().flat_map(|hostname| ["--header".to_owned(), format!("Host: {hostname}")]);
                let command = options.map(str::to_owned).into_iter().chain(limits).chain(header).chain([format!("http://{endpoint}{path}")]).collect();
                Ok(Self::run(helper, command, within).await?.and_then(|status| StatusCode::from_bytes(&status).map_err(|error| error.to_string())))
            }
            Question::Connection => {
                let seconds = limit.as_millis().div_ceil(1_000).to_string();
                let command = ["nc", "-z", "-w", &seconds, &host, &port].map(str::to_owned).into();
                Ok(Self::run(helper, command, within).await?.map(|_| StatusCode::OK))
            }
            Question::Grpc { service } => {
                let command = ["nc", &host, &port].map(str::to_owned).into();
                let dialed = self.docker.attach_exec(helper.id(), ExecConfig { attach_stdin: Some(true), cmd: Some(command), ..ExecConfig::default() }).await?;
                Ok(match timeout(within, grpc_health(dialed.into_stream(), Some(service))).await {
                    Ok(served) => served.map(|()| StatusCode::OK).map_err(|error| Report::new(error).to_string()),
                    Err(_) => Err(format!("its health service gave no answer within {limit:?}")),
                })
            }
        }
    }

    async fn run(helper: &temporary::Container, command: Vec<String>, within: Duration) -> Result<Result<Vec<u8>, String>, DockerError> {
        let program = command.first().cloned().unwrap_or_default();
        let output = helper.run(command, Limits { within, .. }).await?;
        Ok(output.success(|| program).map_err(|failure| failure.to_string()))
    }
}

#[async_trait]
impl Host for Container<'_> {
    async fn read(&self, path: &str) -> Result<Option<Vec<u8>>, RouteError> { Ok(self.docker.read_file(&self.namespace, &self.id, path, Limits { .. }).await?) }

    async fn write(&self, files: &BTreeMap<String, Option<SecretSlice<u8>>>) -> Result<(), RouteError> {
        let removed = files.iter().filter(|(_, contents)| contents.is_none()).map(|(path, _)| path.clone()).collect();
        let uploads = files.iter().filter_map(|(path, contents)| Some(Upload { path: path.clone(), owner: ROOT, bytes: contents.clone()?, .. })).collect();
        Ok(self.docker.update_files(&self.namespace, &self.id, &FileUpdate { uploads, removed, .. }).await?)
    }

    async fn get(&self, url: &str) -> Result<Vec<u8>, RouteError> {
        let command = ["wget", "-qO", "-", url].map(str::to_owned).into();
        Ok(self.docker.output(&self.id, ExecConfig { cmd: Some(command), ..ExecConfig::default() }).await?)
    }

    async fn check(&self, requests: &[HealthRequest]) -> Result<Vec<Result<StatusCode, String>>, RouteError> {
        let helper = temporary::Container::in_network(self.docker, &self.namespace, format!("container:{}", self.id)).await?;
        let asking = requests.iter().map(|request| self.ask(&helper, request)).collect::<Vec<_>>();
        let answers = stream::iter(asking).buffered(self.concurrency.get()).try_collect::<Vec<_>>().await;
        let closed = helper.close().await;
        Ok(answers.and_then(|answers| closed.map(|()| answers))?)
    }

    async fn log(&self) -> Result<Vec<u8>, RouteError> {
        let limits = Limits { within: Duration::from_mins(1), bytes: 1 << 20, .. };
        Ok(self.docker.tail_logs(&self.id, 1_000, limits).await?.into_bytes())
    }
}

// --- [OPERATIONS] ----------------------------------------------------------------------

impl Proxy<Container<'_>> {
    pub async fn import_account(&self, account: &SecretSlice<u8>) -> Result<(), RouteError> {
        let upload = Upload { path: self.account_path(), owner: ROOT, bytes: account.clone(), .. };
        Ok(self.host.docker.restart_with(&self.host.id, vec![upload]).await?)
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

        let leaving = current.ordered().filter(is_filed).collect::<BTreeSet<_>>();
        self.cancel_orders(&leaving).await?;
        if let Some(account) = self.reassigned(&leaving, &joining).await? {
            let files = Startup { directory: &self.directory, entry_points: &[], certificates: to_files, .. }.files()?;
            let uploads = files.into_iter().chain([(self.account_path(), account)]).map(|(path, bytes)| Upload { path, owner: ROOT, bytes, .. }).collect();
            self.host.docker.restart_with(&self.host.id, uploads).await?;
            self.answering(within).await?;
        }
        let (current, left) = (self.certificates().await?, to_resolver.iter().map(|(name, _)| *name).collect::<BTreeSet<_>>());
        self.install_certificates(current.changes(to_files.iter().copied(), |name| left.contains(&name)), within).await
    }

    pub async fn forget_certificates(&self, names: &BTreeSet<SubjectName>, within: Duration) -> Result<(), RouteError> {
        self.cancel_orders(names).await?;
        let leaving = self.certificates().await?.ordered().filter(|name| names.contains(name)).collect();
        if let Some(account) = self.reassigned(&leaving, &[]).await? {
            self.import_account(&account).await?;
            self.answering(within).await?;
        }
        Ok(())
    }

    async fn cancel_orders(&self, names: &BTreeSet<SubjectName>) -> Result<(), RouteError> {
        let cancelling = stream::iter(names).then(async |name| match name {
            SubjectName::Dns(host) => self.cancel_order(host).await,
            SubjectName::Ip(_) => Ok(()),
        });
        cancelling.try_collect::<()>().await
    }
}
