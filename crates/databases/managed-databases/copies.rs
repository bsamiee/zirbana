use core::{num::NonZero, time::Duration};
use std::collections::{BTreeMap, BTreeSet};
use std::sync::Arc;

use jiff::Timestamp;
use secrecy::SecretString;
use serde::{Deserialize, Serialize};
use uuid::Uuid;
use zirbana_accounts::{Condition, Deadline, Intent, ObjectReference, Observation, ProviderError, Refusal, Supplier};

use crate::client::ServerClient;
use crate::servers::{Capacity, Change, CopyMethod, Copying, Network, Origin, Point, Request, Route, Server, Source};
use crate::service::{Administrator, DatabaseService};

// --- [TYPES] ---------------------------------------------------------------------------

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, schemars::JsonSchema)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct CopyOrder {
    pub source: ObjectReference,
    pub point: Point,
    #[schemars(with = "String")]
    pub since: Timestamp,
    pub copying: Copying,
    pub capacity: Capacity,
    pub network: Option<Network>,
    pub sources: Option<BTreeSet<Source>>,
    pub parameters: BTreeMap<String, String>,
    #[schemars(with = "Option<String>")]
    pub expires_at: Option<Timestamp>,
}

impl CopyOrder {
    pub async fn prepare(ServerClient { service, reference, server, .. }: &ServerClient, point: Point) -> Result<Self, ProviderError> {
        let (provider, id) = (service.provider(), &server.identity.id);
        service.named_administrator(server)?;
        let copying = service.copying(server, &point)?;
        let (point, since) = match point {
            Point::Latest => service.latest(server).await?,
            Point::Time(at) => {
                let window = service.window(server).await?;
                let refuse = |refusal| provider.refuse(format_args!("{id} at {at}"), refusal);
                (at >= *window.start()).ok_or_else(|| refuse(Refusal::Invalid("the server keeps no log of that time")))?;
                (at <= *window.end()).ok_or_else(|| refuse(Refusal::State("the log of the server does not reach that time yet")))?;
                (Point::Time(at), at)
            }
            Point::Backup(name) => {
                let backup = service.backups(id).await?.into_iter().find(|backup| backup.id == name);
                let backup = backup.ok_or_else(|| provider.refuse(&name, Refusal::Invalid("the server has no such backup")))?;
                backup.ready.ok_or_else(|| provider.refuse(&name, Refusal::State("the backup is not ready yet")))?;
                (Point::Backup(name), backup.created_at.ok_or_else(|| ProviderError::incomplete(provider, backup.id))?)
            }
        };
        let parameters = service.parameters(server).await?;
        let Server { capacity, network, sources, .. } = &server.observed;
        let capacity = capacity.clone().ok_or_else(|| ProviderError::incomplete(provider, id))?;
        let sources = sources.clone().filter(|_| copying.method != CopyMethod::Branch);
        Ok(Self { source: reference.clone(), point, since, copying, capacity, network: network.clone(), sources, parameters, expires_at: None })
    }

    pub fn temporary(self, service: &dyn DatabaseService, expires_at: Timestamp) -> Result<Self, ProviderError> {
        let left = expires_at.duration_since(Timestamp::now());
        let refuse = |refusal| service.provider().refuse(format_args!("a copy of {} until {expires_at}", self.source.identity.id), refusal);
        left.is_positive().ok_or_else(|| refuse(Refusal::State("it would end before it is made")))?;
        self.copying.lifetime.is_none_or(|longest| left <= longest).ok_or_else(|| refuse(Refusal::Unsupported("its supplier keeps no copy for that long")))?;
        Ok(Self { capacity: Capacity { nodes: Some(NonZero::<u32>::MIN), ..self.capacity }, expires_at: Some(expires_at), ..self })
    }

    pub fn request<'order>(&'order self, name: &'order str) -> Request<'order> {
        Request {
            name,
            origin: Origin::Restored { server: &self.source.identity.id, point: &self.point },
            capacity: &self.capacity,
            network: self.network.as_ref(),
            sources: self.sources.as_ref(),
            expires_at: self.expires_at,
        }
    }

    pub async fn open(&self, service: Arc<dyn DatabaseService>, copy: &ObjectReference) -> Result<Option<ServerClient>, ProviderError> {
        let client = ServerClient::open(service, copy).await?;
        Ok(client.map(|client| match self.copying.method {
            CopyMethod::Branch => ServerClient { firewall: self.source.clone(), ..client },
            CopyMethod::Clone | CopyMethod::Restore => client,
        }))
    }

    pub async fn complete(&self, copy: ServerClient, password: Option<&SecretString>, request: Uuid, within: Duration) -> Result<Copied, ProviderError> {
        let (service, deadline) = (&*copy.service, Deadline::after(within));
        let servers: &dyn Supplier<Server> = service;
        let change = self.request(&copy.reference.identity.id).change(servers.capabilities());
        let server = servers.settle(&copy.reference, &change, request, deadline.left()).await?;
        service.configure(&server, &self.parameters, request, deadline.left()).await?;
        let latest = match self.point {
            Point::Latest => server.observed.created_at.ok_or_else(|| ProviderError::incomplete(service.provider(), &server.identity.id))?.max(self.since),
            Point::Time(at) => at,
            Point::Backup(_) => self.since,
        };
        let route = if self.network.as_ref().is_some_and(|network| !network.public) { Route::Private } else { Route::Public };
        let administrator = copy.issue_administrator(route, password, request, deadline.left()).await?;
        Ok(Copied { client: ServerClient { server, ..copy }, administrator, cutoff: Cutoff { earliest: self.since, latest } })
    }

    pub async fn discard(&self, servers: &dyn Supplier<Server>, name: &str, owner: Uuid, request: Uuid, within: Duration) -> Result<(), ProviderError> {
        let deadline = Deadline::after(within);
        let Some(server) = servers.recover(&self.request(name), owner).await? else { return Ok(()) };
        let copy = servers.record(&server, Some(owner)).await?;
        let expires_at = self.expires_at.or((self.copying.method != CopyMethod::Branch).then_some(self.since));
        let server = match server.condition {
            Condition::Leaving | Condition::Failed(_) => server,
            Condition::Ready | Condition::Pending => match servers.settle(&copy, &Change { expires_at, .. }, request, deadline.left()).await {
                Ok(server) => server,
                Err(error) => {
                    let server = servers.require(&copy).await?;
                    server.failure().is_some().ok_or(error)?;
                    server
                }
            },
        };
        let ending = Observation { observed: Server { expires_at, ..server.observed }, ..server };
        let removal = servers.submit(&Intent::Remove(&copy), Some(&ending), request).await?;
        servers.finish(&removal.operation, "remove the copied server", deadline.left()).await
    }
}

#[derive(Debug)]
pub struct Copied {
    pub client: ServerClient,
    pub administrator: Administrator,
    pub cutoff: Cutoff,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, schemars::JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct Cutoff {
    #[schemars(with = "String")]
    pub earliest: Timestamp,
    #[schemars(with = "String")]
    pub latest: Timestamp,
}
