use core::net::{IpAddr, Ipv4Addr};
use core::{ops::ControlFlow, time::Duration};
use std::{error::Report, io, sync::Arc};

use ipnet::IpNet;
use reqwest::Method;
use secrecy::SecretString;
use tokio::net::TcpStream;
use tokio::sync::oneshot;
use tokio::time::timeout;
use tokio_util::sync::CancellationToken;
use tokio_util::task::TaskTracker;
use uuid::Uuid;
use zirbana_accounts::{Deadline, ObjectReference, Observation, Pending, Provider, ProviderError, Refusal, Supplier, http};

use crate::servers::{AdministratorLogin, AdministratorSource, Change, Endpoint, Firewall, Route, Server, Source, SourceChange};
use crate::service::{Administrator, DatabaseService};

// --- [TYPES] ---------------------------------------------------------------------------

#[derive(Debug, Clone)]
pub struct ServerClient {
    pub service: Arc<dyn DatabaseService>,
    pub reference: ObjectReference,
    pub firewall: ObjectReference,
    pub server: Observation<Server>,
}

impl ServerClient {
    pub async fn open(service: Arc<dyn DatabaseService>, reference: &ObjectReference) -> Result<Option<Self>, ProviderError> {
        let servers: &dyn Supplier<Server> = &*service;
        let server = servers.recorded(reference).await?;
        Ok(server.map(|server| Self { service, reference: reference.clone(), firewall: reference.clone(), server }))
    }

    pub async fn find(service: Arc<dyn DatabaseService>, host: &str) -> Result<Option<Self>, ProviderError> {
        let Some(server) = service.find_host(host).await? else { return Ok(None) };
        let servers: &dyn Supplier<Server> = &*service;
        let reference = servers.record(&server, None).await?;
        Ok(Some(Self { service, reference: reference.clone(), firewall: reference, server }))
    }

    // --- [ADMINISTRATORS]

    pub async fn issue_administrator(&self, route: Route<'_>, password: Option<&SecretString>, request: Uuid, within: Duration) -> Result<Administrator, ProviderError> {
        let (servers, deadline): (&dyn Supplier<Server>, _) = (&*self.service, Deadline::after(within));
        let change = Change { managed_administrator: servers.capabilities().administrator == AdministratorSource::SecretStore, .. };
        let server = servers.settle(&self.reference, &change, request, deadline.left()).await?;
        let AdministratorLogin { user, password: source, .. } = self.service.named_administrator(&server)?;
        (*source != AdministratorSource::Caller || password.is_some()).ok_or_else(|| self.service.unsigned(&server, *source))?;
        let operation = self.service.reset_administrator(&server, user, password, request).await?;
        servers.finish(&operation, "set the password of the database administrator", deadline.left()).await?;
        self.service.administrator(&server, route, password).await
    }

    pub async fn administer<T, E: From<ProviderError>>(
        &self,
        tasks: &TaskTracker,
        route: Route<'_>,
        password: Option<&SecretString>,
        within: Duration,
        work: impl AsyncFnOnce(&Administrator) -> Result<T, E>,
    ) -> (Result<T, E>, Result<(), ProviderError>) {
        match self.service.administrator(&self.server, route, password).await {
            Ok(administrator) => self.reach(tasks, &administrator.endpoint, None, within, async || work(&administrator).await).await,
            Err(error) => (Err(error.into()), Ok(())),
        }
    }

    // --- [ADMISSION]

    pub async fn reach<T, E: From<ProviderError>>(
        &self,
        tasks: &TaskTracker,
        endpoint: &Endpoint,
        address: Option<IpNet>,
        within: Duration,
        work: impl AsyncFnOnce() -> Result<T, E>,
    ) -> (Result<T, E>, Result<(), ProviderError>) {
        let (provider, deadline) = (self.service.provider(), Deadline::after(within));
        let own = match deadline.run(self.excluded(endpoint, address)).await.unwrap_or(Err(ProviderError::TimedOut)) {
            Ok(Some(own)) => own,
            Ok(None) => return (work().await, Ok(())),
            Err(error) => return (Err(error.into()), Ok(())),
        };
        let (release, (report, admitted)) = (CancellationToken::new(), oneshot::channel());
        let withdrawal = tasks.spawn(admit(Arc::clone(&self.service), self.firewall.clone(), own, release.clone(), report));
        let release = release.drop_guard();
        let working = async {
            let answer = deadline.run(admitted).await.ok_or_else(|| provider.refuse(&endpoint.host, Refusal::State("its firewall did not admit this computer in time")))?;
            answer.map_err(ProviderError::sdk(provider, "admit this computer")).flatten()?;
            answers(provider, endpoint, own, deadline).await?;
            work().await
        };
        let worked = working.await;
        drop(release);
        (worked, withdrawal.await.map_err(ProviderError::sdk(provider, "withdraw the admission of this computer")).flatten())
    }

    async fn excluded(&self, endpoint: &Endpoint, address: Option<IpNet>) -> Result<Option<IpNet>, ProviderError> {
        let can_admit = self.firewall.owner.is_some() && endpoint.private != Some(true) && self.service.capabilities().firewall != Firewall::SecurityGroups;
        let Some(sources) = self.server.observed.sources.as_ref().filter(|sources| can_admit && !sources.contains(&Source::EVERYONE)) else { return Ok(None) };
        let own = match address {
            Some(address) => address,
            None => public_address().await?,
        };
        Ok((!sources.iter().any(|source| source.contains(&own))).then_some(own))
    }
}

// --- [OPERATIONS] ----------------------------------------------------------------------

pub async fn public_address() -> Result<IpNet, ProviderError> {
    let client = http::Client::hosted(Provider::Aws, "https://checkip.amazonaws.com")?;
    let answer = client.send(client.request(Method::GET, [])?).await?;
    let address = str::from_utf8(&answer.body).ok().and_then(|text| text.trim().parse::<Ipv4Addr>().ok());
    address.map(|address| IpNet::from(IpAddr::V4(address))).ok_or_else(|| ProviderError::incomplete(Provider::Aws, "the public address of this computer"))
}

async fn answers(provider: Provider, Endpoint { host, port, .. }: &Endpoint, own: IpNet, deadline: Deadline) -> Result<(), ProviderError> {
    let dial = async || -> io::Result<TcpStream> { timeout(Duration::from_secs(5), TcpStream::connect(format!("{host}:{port}"))).await? };
    let observe = async || match dial().await {
        Ok(_) => Ok(ControlFlow::Break(())),
        Err(error) => Ok(ControlFlow::Continue(Pending { reason: ProviderError::sdk(provider, "reach the database server from this computer")(error), after: None })),
    };
    let expired = |last: Option<ProviderError>| last.unwrap_or_else(|| provider.refuse(format_args!("{host} from {own}"), Refusal::State("it did not answer after it admitted this address")));
    deadline.poll(observe, expired).await
}

async fn admit(service: Arc<dyn DatabaseService>, server: ObjectReference, own: IpNet, released: CancellationToken, report: oneshot::Sender<Result<(), ProviderError>>) -> Result<(), ProviderError> {
    let source = &Source::Network(own);
    let admitted = change_sources(&*service, &server, SourceChange::Admit(source)).await;
    let is_refused = admitted.as_ref().is_err_and(ProviderError::is_rejected);
    drop(report.send(admitted));
    if is_refused {
        return Ok(());
    }
    released.cancelled().await;
    let withdrawn = change_sources(&*service, &server, SourceChange::Withdraw(source)).await.map_err(ProviderError::unconfirmed);
    withdrawn.inspect_err(|error| tracing::warn!(error = %Report::new(error), server = %server.identity.id, address = %own, "the firewall of the server may still admit this computer"))
}

async fn change_sources(servers: &dyn Supplier<Server>, server: &ObjectReference, change: SourceChange<'_>) -> Result<(), ProviderError> {
    servers.settle(server, &Change { sources: Some(change), .. }, Uuid::new_v4(), servers.limits().step).await.map(drop)
}
