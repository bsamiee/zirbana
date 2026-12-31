use core::{num::NonZero, time::Duration};
use std::collections::BTreeMap;
use std::error::Report;

use async_trait::async_trait;
use futures::future::{OptionFuture, join_all};
use futures::{StreamExt, TryStreamExt, stream};
use http::StatusCode;
use secrecy::SecretSlice;
use tokio::time::timeout;
use zirbana_docker::containers::files::{FileOwner, FileUpdate, Upload};
use zirbana_docker::containers::{self, temporary};
use zirbana_docker::{DockerError, ProjectClient};
use zirbana_service_manager::grpc_health;

use super::{Check, Endpoint, Failure, HealthRequest, Host, Protocol, Proxies, Proxy, RouteError};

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

    async fn ask(helper: &temporary::Container, HealthRequest { hostname, endpoint, protocol, probe }: &HealthRequest) -> Result<Result<StatusCode, String>, DockerError> {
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
                let command = options.map(str::to_owned).into_iter().chain(limits).chain(header).chain([format!("http://{endpoint}{path}")]);
                Ok(Self::run(helper, "curl", command, within).await?.and_then(|status| StatusCode::from_bytes(&status).map_err(|error| error.to_string())))
            }
            Check::Connection => {
                let seconds = probe.timeout.as_millis().div_ceil(1_000).to_string();
                Ok(Self::run(helper, "nc", ["nc", "-z", "-w", &seconds, &host, &port], within).await?.map(|_| StatusCode::OK))
            }
            Check::Grpc { service } => {
                let served = match (Self::serves(helper, [&host, &port], "", within).await?, service) {
                    (Ok(()), Some(service)) => Self::serves(helper, [&host, &port], service, within).await?,
                    (served, _) => served,
                };
                Ok(served.map(|()| StatusCode::OK))
            }
        }
    }

    async fn serves(helper: &temporary::Container, [host, port]: [&str; 2], service: &str, within: Duration) -> Result<Result<(), String>, DockerError> {
        let dialed = helper.commands().open(["nc", host, port]).await?;
        let answer = timeout(within, grpc_health(dialed, Some(service))).await;
        Ok(answer.map_or_else(|_| Err(format!("its health service gave no answer within {within:?}")), |served| served.map_err(|error| Report::new(error).to_string())))
    }

    async fn run(helper: &temporary::Container, program: &str, words: impl IntoIterator<Item: AsRef<str>>, within: Duration) -> Result<Result<Vec<u8>, String>, DockerError> {
        Ok(helper.commands().within(within).run(words).await?.success(program).map_err(|failure| failure.to_string()))
    }
}

#[async_trait]
impl Host for Container {
    async fn read(&self, path: &str) -> Result<Option<Vec<u8>>, RouteError> { Ok(self.docker.read_file(&self.id, path).await?) }

    async fn write(&self, files: &BTreeMap<String, Option<SecretSlice<u8>>>) -> Result<(), RouteError> {
        let removed = files.iter().filter(|(_, contents)| contents.is_none()).map(|(path, _)| path.clone()).collect();
        let uploads = files.iter().filter_map(|(path, contents)| Some(Upload { path: path.clone(), owner: ROOT, bytes: contents.clone()?, .. })).collect();
        Ok(self.docker.update_files(&self.id, &FileUpdate { uploads, removed, .. }).await?)
    }

    async fn restart_with(&self, files: &BTreeMap<String, SecretSlice<u8>>) -> Result<(), RouteError> {
        let uploads = files.iter().map(|(path, bytes)| Upload { path: path.clone(), owner: ROOT, bytes: bytes.clone(), .. }).collect();
        Ok(self.docker.restart_with(&self.id, uploads).await?)
    }

    async fn get(&self, url: &str) -> Result<Vec<u8>, RouteError> { Ok(self.docker.commands(&self.id).exec(["wget", "-qO", "-", url]).await?) }

    async fn check(&self, requests: &[HealthRequest]) -> Result<Vec<Result<StatusCode, String>>, RouteError> {
        let helper = temporary::Container::beside(&self.docker, &self.id).await?;
        let asking = requests.iter().map(|request| Self::ask(&helper, request)).collect::<Vec<_>>();
        let answers = stream::iter(asking).buffered(self.docker.concurrency.get()).try_collect::<Vec<_>>().await;
        let closed = helper.close().await;
        Ok(answers.and_then(|answers| closed.map(|()| answers))?)
    }

    async fn log(&self) -> Result<Vec<u8>, RouteError> { Ok(self.docker.tail_logs(&self.id, 1_000, Duration::from_mins(1)).await?.into_bytes()) }
}

// --- [OPERATIONS] ----------------------------------------------------------------------

impl Proxy<Container> {
    pub async fn outage(&self, failure: &RouteError) -> Result<String, DockerError> {
        let container = self.host.docker.container(&self.host.id).await?;
        let is_running = container.is_some_and(|container| container.is_running());
        Ok(if is_running { Report::new(failure).to_string() } else { "its container does not run".to_owned() })
    }
}

impl<K: Clone + Ord> Proxies<'_, K, Container> {
    pub async fn outages(&self, failure: &Failure<K>) -> BTreeMap<K, Result<String, DockerError>> {
        let failures = if let Failure::Proxies(failures) = failure { Some(failures) } else { None };
        let asking = failures.into_iter().flatten().map(async |(name, failure)| {
            let proxy = self.members.get(name);
            let is_back = async || OptionFuture::from(proxy.map(|proxy| proxy.answering(self.loads_within))).await.is_some_and(|answer| answer.is_ok());
            match failure {
                RouteError::Path { .. }
                | RouteError::Duplicate { .. }
                | RouteError::Revision { .. }
                | RouteError::Unready(_)
                | RouteError::Uncertified { .. }
                | RouteError::Overlapping { .. }
                | RouteError::ResolverAbsent => None,
                RouteError::Host(_) | RouteError::Docker(_) if is_back().await => None,
                RouteError::Decode(_) | RouteError::Unloaded { .. } | RouteError::Unanswered { .. } | RouteError::LeftOut | RouteError::Host(_) | RouteError::Docker(_) => {
                    let outage = OptionFuture::from(proxy.map(|proxy| proxy.outage(failure))).await;
                    Some((name.clone(), outage.unwrap_or_else(|| Ok(failure.to_string()))))
                }
            }
        });
        join_all(asking).await.into_iter().flatten().collect()
    }
}
