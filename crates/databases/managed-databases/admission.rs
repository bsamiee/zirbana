use core::net::{IpAddr, Ipv4Addr};
use core::{ops::ControlFlow, time::Duration};
use std::{collections::BTreeSet, io, sync::Arc};

use ipnet::IpNet;
use reqwest::Method;
use tokio::net::TcpStream;
use tokio::sync::oneshot;
use tokio::task::JoinHandle;
use tokio::time::timeout;
use tokio_util::sync::{CancellationToken, DropGuard};
use uuid::Uuid;
use zirbana_accounts::{Deadline, ObjectReference, Observation, Pending, Provider, ProviderError, Refusal, STEP_LIMIT, Supplier, http};

use crate::servers::{Access, Change, Endpoint, Server, Source};

// --- [TYPES] ---------------------------------------------------------------------------

#[derive(Debug)]
pub struct Opening {
    provider: Provider,
    endpoint: Endpoint,
    admitted: Option<oneshot::Receiver<Result<Option<IpNet>, ProviderError>>>,
    release: DropGuard,
    withdrawal: JoinHandle<Result<(), ProviderError>>,
}

impl Opening {
    #[must_use]
    pub fn start(servers: Arc<dyn Access>, held: &ObjectReference, server: &Observation<Server>, endpoint: &Endpoint, address: Option<IpNet>) -> Self {
        let (release, (report, admitted)) = (CancellationToken::new(), oneshot::channel());
        let can_admit = held.owner.is_some() && endpoint.private != Some(true) && servers.capabilities().admits_networks;
        let sources = server.observed.sources.clone().filter(|sources| can_admit && !sources.contains(&Source::EVERYONE));
        let provider = servers.provider();
        let withdrawal = tokio::spawn(hold(servers, held.clone(), sources, address, release.clone(), report));
        Self { provider, endpoint: endpoint.clone(), admitted: Some(admitted), release: release.drop_guard(), withdrawal }
    }

    pub async fn ready(&mut self, within: Duration) -> Result<(), ProviderError> {
        let Self { provider, endpoint: Endpoint { host, port, .. }, admitted, .. } = self;
        let Some(admitted) = admitted.take() else { return Ok(()) };
        let Some(own) = admitted.await.map_err(ProviderError::sdk(*provider, "admit this computer"))?? else { return Ok(()) };
        let dial = async || -> io::Result<TcpStream> { timeout(Duration::from_secs(5), TcpStream::connect((host.as_str(), *port))).await? };
        let observe = async || match dial().await {
            Ok(_) => Ok(ControlFlow::Break(())),
            Err(error) => Ok(ControlFlow::Continue(Pending { reason: ProviderError::sdk(*provider, "reach the database server from this computer")(error), after: None })),
        };
        let expired = |last: Option<ProviderError>| last.unwrap_or_else(|| provider.refuse(format_args!("{host} from {own}"), Refusal::State("it did not answer after it admitted this address")));
        Deadline::after(within).poll(observe, expired).await
    }

    pub async fn close(self) -> Result<(), ProviderError> {
        let Self { provider, release, withdrawal, .. } = self;
        drop(release);
        withdrawal.await.map_err(ProviderError::sdk(provider, "withdraw the admission of this computer"))?
    }
}

// --- [OPERATIONS] ----------------------------------------------------------------------

pub async fn public_address() -> Result<IpNet, ProviderError> {
    let client = http::Client::hosted(Provider::Aws, "https://checkip.amazonaws.com")?;
    let answer = client.send(client.request(Method::GET, [])?).await?.accepted()?;
    let address = str::from_utf8(&answer.body).ok().and_then(|text| text.trim().parse::<Ipv4Addr>().ok());
    address.map(|address| IpNet::from(IpAddr::V4(address))).ok_or_else(|| ProviderError::incomplete(Provider::Aws, "the public address of this computer"))
}

async fn hold(
    servers: Arc<dyn Access>,
    held: ObjectReference,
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
        let is_admitted = sources.iter().any(|source| source.contains(&own));
        Ok::<_, ProviderError>((!is_admitted).then_some((own, sources)))
    };
    let Some(widened) = released.run_until_cancelled(widened).await else { return Ok(()) };
    let (own, sources) = match widened {
        Ok(Some(widened)) => widened,
        settled => {
            drop(report.send(settled.map(|_| None)));
            return Ok(());
        }
    };
    match admit(&*servers, &held, &sources.iter().cloned().chain([Source::Network(own)]).collect()).await {
        Err(error) if error.is_rejected() => {
            drop(report.send(Err(error)));
            Ok(())
        }
        admitted => {
            drop(report.send(admitted.map(|()| Some(own))));
            released.cancelled().await;
            let unknown = || servers.provider().refuse(format_args!("{}, which may still admit {own}", held.identity.id), Refusal::State("its supplier does not say who reaches it"));
            let server = (&*servers as &dyn Supplier<Server>).require(&held).await.map_err(ProviderError::unconfirmed)?;
            let current = server.observed.sources.ok_or_else(|| unknown().unconfirmed())?;
            admit(&*servers, &held, &(&current - &[Source::Network(own)].into())).await
        }
    }
}

async fn admit(servers: &dyn Supplier<Server>, held: &ObjectReference, sources: &BTreeSet<Source>) -> Result<(), ProviderError> {
    let sent = servers.change(held, &Change { sources: Some(sources), .. }, Uuid::new_v4()).await?;
    servers.finish(sent.operation.as_ref(), "change who reaches the database server", STEP_LIMIT).await.map_err(ProviderError::unconfirmed)
}
