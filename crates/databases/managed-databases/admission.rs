use core::net::{IpAddr, Ipv4Addr};
use core::{ops::ControlFlow, time::Duration};
use std::{collections::BTreeSet, error::Report, io, sync::Arc};

use ipnet::IpNet;
use reqwest::Method;
use tokio::net::TcpStream;
use tokio::sync::oneshot;
use tokio::task::JoinHandle;
use tokio::time::timeout;
use tokio_util::sync::{CancellationToken, DropGuard};
use tokio_util::task::TaskTracker;
use uuid::Uuid;
use zirbana_accounts::{Deadline, ObjectReference, Observation, Pending, Provider, ProviderError, Refusal, Supplier, http};

use crate::servers::{Access, Change, Endpoint, Firewall, Server, Source, SourceChange};

// --- [TYPES] ---------------------------------------------------------------------------

#[derive(Debug)]
pub struct Opening {
    provider: Provider,
    endpoint: Endpoint,
    admitted: oneshot::Receiver<Result<Option<IpNet>, ProviderError>>,
    release: DropGuard,
    withdrawal: JoinHandle<Result<(), ProviderError>>,
}

impl Opening {
    #[must_use]
    pub fn start(tasks: &TaskTracker, servers: Arc<dyn Access>, reference: &ObjectReference, server: &Observation<Server>, endpoint: &Endpoint, address: Option<IpNet>) -> Self {
        let (release, (report, admitted)) = (CancellationToken::new(), oneshot::channel());
        let can_admit = reference.owner.is_some() && endpoint.private != Some(true) && servers.capabilities().firewall != Firewall::SecurityGroups;
        let sources = server.observed.sources.clone().filter(|sources| can_admit && !sources.contains(&Source::EVERYONE));
        let provider = servers.provider();
        let withdrawal = tasks.spawn(hold(servers, reference.clone(), sources, address, release.clone(), report));
        Self { provider, endpoint: endpoint.clone(), admitted, release: release.drop_guard(), withdrawal }
    }

    pub async fn during<T, E: From<ProviderError>>(self, within: Duration, work: impl AsyncFnOnce() -> Result<T, E>) -> (Result<T, E>, Result<(), ProviderError>) {
        let Self { provider, endpoint, admitted, release, withdrawal } = self;
        let working = async {
            reach(provider, &endpoint, admitted, Deadline::after(within)).await?;
            work().await
        };
        let worked = working.await;
        drop(release);
        let withdrawn = withdrawal.await.map_err(ProviderError::sdk(provider, "withdraw the admission of this computer"));
        (worked, withdrawn.flatten())
    }
}

// --- [OPERATIONS] ----------------------------------------------------------------------

pub async fn public_address() -> Result<IpNet, ProviderError> {
    let client = http::Client::hosted(Provider::Aws, "https://checkip.amazonaws.com")?;
    let answer = client.send(client.request(Method::GET, [])?).await?.accepted()?;
    let address = str::from_utf8(&answer.body).ok().and_then(|text| text.trim().parse::<Ipv4Addr>().ok());
    address.map(|address| IpNet::from(IpAddr::V4(address))).ok_or_else(|| ProviderError::incomplete(Provider::Aws, "the public address of this computer"))
}

async fn reach(provider: Provider, Endpoint { host, port, .. }: &Endpoint, admitted: oneshot::Receiver<Result<Option<IpNet>, ProviderError>>, deadline: Deadline) -> Result<(), ProviderError> {
    let answer = deadline.run(admitted).await.ok_or_else(|| provider.refuse(host, Refusal::State("its firewall did not admit this computer in time")))?;
    let Some(own) = answer.map_err(ProviderError::sdk(provider, "admit this computer"))?? else { return Ok(()) };
    let dial = async || -> io::Result<TcpStream> { timeout(Duration::from_secs(5), TcpStream::connect(format!("{host}:{port}"))).await? };
    let observe = async || match dial().await {
        Ok(_) => Ok(ControlFlow::Break(())),
        Err(error) => Ok(ControlFlow::Continue(Pending { reason: ProviderError::sdk(provider, "reach the database server from this computer")(error), after: None })),
    };
    let expired = |last: Option<ProviderError>| last.unwrap_or_else(|| provider.refuse(format_args!("{host} from {own}"), Refusal::State("it did not answer after it admitted this address")));
    deadline.poll(observe, expired).await
}

async fn hold(
    servers: Arc<dyn Access>,
    reference: ObjectReference,
    sources: Option<BTreeSet<Source>>,
    address: Option<IpNet>,
    released: CancellationToken,
    report: oneshot::Sender<Result<Option<IpNet>, ProviderError>>,
) -> Result<(), ProviderError> {
    let widened = async {
        let Some(sources) = sources else { return Ok(None) };
        let own = match address {
            Some(address) => address,
            None => public_address().await?,
        };
        Ok::<_, ProviderError>((!sources.iter().any(|source| source.contains(&own))).then_some(own))
    };
    let Some(widened) = released.run_until_cancelled(widened).await else { return Ok(()) };
    let address = match widened {
        Ok(Some(address)) => address,
        settled => {
            drop(report.send(settled));
            return Ok(());
        }
    };
    let own = &Source::Network(address);
    match change_sources(&*servers, &reference, SourceChange::Admit(own)).await {
        Err(error) if error.is_rejected() => {
            drop(report.send(Err(error)));
            Ok(())
        }
        admitted => {
            drop(report.send(admitted.map(|()| Some(address))));
            released.cancelled().await;
            let withdrawn = change_sources(&*servers, &reference, SourceChange::Withdraw(own)).await.map_err(ProviderError::unconfirmed);
            withdrawn.inspect_err(|error| tracing::warn!(error = %Report::new(error), server = %reference.identity.id, %address, "the firewall of the server may still admit this computer"))
        }
    }
}

async fn change_sources(servers: &dyn Supplier<Server>, reference: &ObjectReference, change: SourceChange<'_>) -> Result<(), ProviderError> {
    servers.settle(reference, &Change { sources: Some(change), .. }, Uuid::new_v4(), servers.limits().step).await.map(drop)
}
