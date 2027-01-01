use core::net::{IpAddr, Ipv4Addr};
use core::{iter, ops::ControlFlow, time::Duration};
use std::{collections::BTreeSet, error::Report, io, sync::Arc};

use futures::StreamExt;
use futures::future::{join, join_all};
use ipnet::IpNet;
use itertools::Itertools;
use reqwest::Method;
use secrecy::SecretString;
use tokio::net::{TcpStream, lookup_host};
use tokio::sync::oneshot;
use tokio::time::timeout;
use tokio_util::task::TaskTracker;
use uuid::Uuid;
use zirbana_accounts::{Deadline, ObjectReference, Observation, Pending, Provider, ProviderError, Refusal, Supplier, http};

use crate::endpoints::ServerName;
use crate::servers::{AdministratorLogin, AdministratorSource, Change, Endpoint, Firewall, Login, Request, Route, Server, Source, SourceChange};
use crate::service::{DatabaseService, Trust};

// --- [TYPES] ---------------------------------------------------------------------------

#[derive(Debug, Clone)]
pub struct ServerClient {
    pub service: Arc<dyn DatabaseService>,
    pub reference: ObjectReference,
    pub firewall: ObjectReference,
    pub server: Observation<Server>,
}

impl ServerClient {
    pub async fn order(service: Arc<dyn DatabaseService>, request: &Request<'_>, owner: Uuid, earlier: Option<Duration>, within: Duration) -> Result<Self, ProviderError> {
        let servers: &dyn Supplier<Server> = &*service;
        let (reference, server) = servers.order(request, owner, earlier, &[], within).await?;
        Ok(Self { service, reference: reference.clone(), firewall: reference, server })
    }

    pub async fn open(service: Arc<dyn DatabaseService>, reference: &ObjectReference) -> Result<Option<Self>, ProviderError> {
        let servers: &dyn Supplier<Server> = &*service;
        let server = servers.recorded(reference).await?;
        Ok(server.map(|server| Self { service, reference: reference.clone(), firewall: reference.clone(), server }))
    }

    pub async fn find(service: Arc<dyn DatabaseService>, name: &str) -> Result<Option<Self>, ProviderError> {
        let (servers, parsed): (&dyn Supplier<Server>, _) = (&*service, ServerName::parse(name));
        let (listed, unread): (Vec<_>, Vec<_>) = servers.list().collect::<Vec<_>>().await.into_iter().partition_result();
        let aliased = if parsed.is_none() && !listed.is_empty() { addresses(name.to_owned()).await } else { BTreeSet::new() };
        let leads_here = async |server: &Observation<Server>| {
            let is_reported = match &parsed {
                Some(ServerName { account: Some(_), region, id, .. }) => server.location.region == *region && id.as_ref() == Some(&server.identity.id),
                Some(_) | None => server.observed.reached(Route::Host(name)).next().is_some(),
            };
            let hosts = server.observed.endpoints.iter().filter(|_| !aliased.is_empty()).map(|endpoint| addresses(endpoint.host.to_string()));
            is_reported || join_all(hosts).await.iter().any(|own| !own.is_disjoint(&aliased))
        };
        let answers = join_all(listed.iter().map(leads_here)).await;
        let Some((server, _)) = iter::zip(listed, answers).find(|(_, leads_here)| *leads_here) else { return unread.into_iter().next().map_or(Ok(None), Err) };
        let reference = servers.record(&server, None).await?;
        let is_held = parsed.and_then(|parsed| parsed.account).is_none_or(|account| reference.account.as_ref() == Some(&account));
        Ok(is_held.then(|| Self { service, reference: reference.clone(), firewall: reference, server }))
    }

    pub async fn settle(&self, change: &Change<'_>, request: Uuid, within: Duration) -> Result<Self, ProviderError> {
        let servers: &dyn Supplier<Server> = &*self.service;
        Ok(Self { server: servers.settle(&self.reference, change, request, within).await?, ..self.clone() })
    }

    fn refuse(&self, reason: &'static str) -> ProviderError { self.service.provider().refuse(&self.server.identity.id, Refusal::State(reason)) }

    // --- [ADMINISTRATORS]

    pub async fn administrator(&self, route: Route<'_>, password: Option<&SecretString>) -> Result<Administrator, ProviderError> {
        let (service, server, login) = (&*self.service, &self.server, self.named_administrator()?);
        let endpoint = server.observed.endpoint(route).ok_or_else(|| self.refuse("it has no endpoint on the selected network"))?;
        let (held, trust) = join(service.administrator_password(server), service.trust(server)).await;
        let password = held?.or_else(|| password.cloned()).ok_or_else(|| self.unsigned())?;
        Ok(Administrator { endpoint: endpoint.clone(), trust: trust?, login: Login { user: login.user.clone(), password }, database: login.database.clone() })
    }

    pub async fn issue_administrator(&self, route: Route<'_>, password: Option<&SecretString>, request: Uuid, within: Duration) -> Result<Administrator, ProviderError> {
        let (service, deadline) = (&*self.service, Deadline::after(within));
        let holder = service.capabilities().administrator;
        (holder != AdministratorSource::Caller || password.is_some()).ok_or_else(|| self.unsigned())?;
        let client = self.settle(&Change { administrator: Some(holder), .. }, request, deadline.left()).await?;
        let operation = service.reset_administrator(&client.server, &client.named_administrator()?.user, password, request).await?;
        service.finish(&operation, "set the password of the database administrator", deadline.left()).await?;
        client.administrator(route, password).await
    }

    pub async fn administer<T, E: From<ProviderError>>(
        &self,
        tasks: &TaskTracker,
        route: Route<'_>,
        password: Option<&SecretString>,
        within: Duration,
        work: impl AsyncFnOnce(&Administrator) -> Result<T, E>,
    ) -> (Result<T, E>, Result<(), ProviderError>) {
        match self.administrator(route, password).await {
            Ok(administrator) => self.reach(tasks, &administrator.endpoint, None, within, async || work(&administrator).await).await,
            Err(error) => (Err(error.into()), Ok(())),
        }
    }

    pub(crate) fn named_administrator(&self) -> Result<&AdministratorLogin, ProviderError> {
        let login = self.server.observed.administrator.as_ref();
        login.ok_or_else(|| self.refuse("its supplier names no administrator. The credential in use needs the right to read the connection of the server"))
    }

    fn unsigned(&self) -> ProviderError {
        self.refuse("no password of its administrator is at hand. Pass the one you hold, or sign in to the account with the right to read the credentials of databases")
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
        let ((release, released), (report, admitted)) = (oneshot::channel::<()>(), oneshot::channel());
        let withdrawal = tasks.spawn(self.clone().admit(own, released, report));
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
        let can_admit = self.firewall.owner.is_some() && endpoint.is_on(Route::Public) && self.service.capabilities().firewall != Firewall::SecurityGroups;
        let is_shut = self.server.observed.sources.as_ref().is_some_and(|sources| can_admit && !sources.contains(&Source::EVERYONE));
        let own = match address {
            _ if !is_shut => return Ok(None),
            Some(address) => address,
            None => public_address().await?,
        };
        Ok((!self.server.observed.admits(&own)).then_some(own))
    }

    async fn admit(self, own: IpNet, released: oneshot::Receiver<()>, report: oneshot::Sender<Result<(), ProviderError>>) -> Result<(), ProviderError> {
        let (source, none) = (BTreeSet::from([Source::Network(own)]), BTreeSet::new());
        let admitted = self.adjust_sources(&source, &none).await;
        let is_refused = admitted.as_ref().is_err_and(ProviderError::is_rejected);
        drop(report.send(admitted));
        if is_refused {
            return Ok(());
        }
        drop(released.await);
        let withdrawn = self.adjust_sources(&none, &source).await.map_err(ProviderError::unconfirmed);
        withdrawn.inspect_err(|error| tracing::warn!(error = %Report::new(error), server = %self.firewall.identity.id, address = %own, "the firewall of the server may still admit this computer"))
    }

    async fn adjust_sources(&self, admit: &BTreeSet<Source>, withdraw: &BTreeSet<Source>) -> Result<(), ProviderError> {
        let (servers, change): (&dyn Supplier<Server>, _) = (&*self.service, Change { sources: Some(SourceChange::Adjust { admit, withdraw }), .. });
        servers.settle(&self.firewall, &change, Uuid::new_v4(), servers.limits().step).await.map(drop)
    }
}

#[derive(Debug)]
pub struct Administrator {
    pub endpoint: Endpoint,
    pub trust: Trust,
    pub login: Login,
    pub database: String,
}

// --- [OPERATIONS] ----------------------------------------------------------------------

pub async fn public_address() -> Result<IpNet, ProviderError> {
    let client = http::Client::hosted(Provider::Aws, "https://checkip.amazonaws.com")?;
    let answer = client.send(client.request(Method::GET, [])?).await?;
    let address = str::from_utf8(&answer.body).ok().and_then(|text| text.trim().parse::<Ipv4Addr>().ok());
    address.map(|address| IpNet::from(IpAddr::V4(address))).ok_or_else(|| ProviderError::incomplete(Provider::Aws, "the public address of this computer"))
}

async fn addresses(host: String) -> BTreeSet<IpAddr> { lookup_host((host, 0)).await.into_iter().flatten().map(|address| address.ip()).collect() }

async fn answers(provider: Provider, Endpoint { host, port, .. }: &Endpoint, own: IpNet, deadline: Deadline) -> Result<(), ProviderError> {
    let dial = async || -> io::Result<TcpStream> { timeout(Duration::from_secs(5), TcpStream::connect(format!("{host}:{port}"))).await? };
    let observe = async || match dial().await {
        Ok(_) => Ok(ControlFlow::Break(())),
        Err(error) => Ok(ControlFlow::Continue(Pending { reason: ProviderError::sdk(provider, "reach the database server from this computer")(error), after: None })),
    };
    let expired = |last: Option<ProviderError>| last.unwrap_or_else(|| provider.refuse(format_args!("{host} from {own}"), Refusal::State("it did not answer after it admitted this address")));
    deadline.poll(observe, expired).await
}
