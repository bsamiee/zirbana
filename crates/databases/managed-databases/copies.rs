use core::{num::NonZero, ops::ControlFlow, time::Duration};
use std::collections::BTreeSet;

use jiff::Timestamp;
use secrecy::SecretString;
use serde::{Deserialize, Serialize};
use uuid::Uuid;
use zirbana_accounts::{Deadline, ObjectReference, Observation, Pending, ProviderError, Refusal, Supplier};

use crate::servers::{Access, Capacity, Connection, Engine, Network, Origin, Point, Request, Route, Server, Software, Source};

// --- [TYPES] ---------------------------------------------------------------------------

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, schemars::JsonSchema)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct CopyOrder {
    pub source: ObjectReference,
    pub engine: Engine,
    pub point: Point,
    #[schemars(with = "String")]
    pub since: Timestamp,
    pub capacity: Capacity,
    pub network: Option<Network>,
    pub sources: Option<BTreeSet<Source>>,
    #[schemars(with = "String")]
    pub expires_at: Timestamp,
}

impl CopyOrder {
    pub async fn prepare(servers: &dyn Access, source: &ObjectReference, point: Point, sources: Option<BTreeSet<Source>>, expires_at: Timestamp) -> Result<Self, ProviderError> {
        let (provider, id) = (servers.provider(), &source.identity.id);
        let server = (servers as &dyn Supplier<Server>).require(source).await?;
        let (point, since) = match point {
            Point::Latest => servers.latest(&server).await?,
            Point::Time(at) => {
                let is_kept = servers.window(&server).await?.contains(&at);
                is_kept.then_some((Point::Time(at), at)).ok_or_else(|| provider.refuse(format_args!("{id} at {at}"), Refusal::State("the server cannot return to that time")))?
            }
            Point::Backup(name) => {
                let backup = servers.backups(id).await?.into_iter().find(|backup| backup.id == name && backup.ready);
                let backup = backup.ok_or_else(|| provider.refuse(&name, Refusal::State("the server has no such backup that is ready")))?;
                (Point::Backup(name), backup.created_at.ok_or_else(|| ProviderError::incomplete(provider, backup.id))?)
            }
        };
        let Server { engine, capacity, network, endpoints, .. } = server.observed;
        let Software::Known(engine) = engine else { return Err(provider.refuse(id, Refusal::Unsupported("a server of this engine cannot be ordered"))) };
        let capacity = Capacity { nodes: Some(NonZero::<u32>::MIN), ..capacity.ok_or_else(|| ProviderError::incomplete(provider, id))? };
        let public = endpoints.iter().any(|endpoint| endpoint.private != Some(true));
        Ok(Self { source: source.clone(), engine, point, since, capacity, network: network.map(|name| Network { id: name, dns_zone: None, public }), sources, expires_at })
    }

    #[must_use]
    pub fn request<'order>(&'order self, name: &'order str) -> Request<'order> {
        Request {
            name,
            engine: self.engine,
            origin: Origin::Restored { server: &self.source.identity.id, point: &self.point },
            capacity: &self.capacity,
            network: self.network.as_ref(),
            sources: self.sources.as_ref(),
            expires_at: Some(self.expires_at),
        }
    }

    pub async fn complete(&self, servers: &dyn Access, copy: &ObjectReference, password: &SecretString, request: Uuid, within: Duration) -> Result<Copied, ProviderError> {
        let (suppliers, deadline) = (servers as &dyn Supplier<Server>, Deadline::after(within));
        started(suppliers, copy, deadline).await?;
        let change = self.request(&copy.identity.id).change(servers.capabilities());
        let server = suppliers.settle(copy, &change, request, deadline.left()).await?;
        let cutoff = self.cutoff(&server.observed).ok_or_else(|| ProviderError::incomplete(servers.provider(), &copy.identity.id))?;
        let connection = servers.issue_administrator(copy, self.route(), password, request, deadline.left()).await?;
        Ok(Copied { server, connection, cutoff })
    }

    pub async fn discard(&self, servers: &dyn Access, name: &str, owner: Uuid, request: Uuid, within: Duration) -> Result<(), ProviderError> {
        let (suppliers, deadline) = (servers as &dyn Supplier<Server>, Deadline::after(within));
        let Some(server) = suppliers.recover(&self.request(name), owner).await? else { return Ok(()) };
        let copy = suppliers.record(&server, Some(owner)).await?;
        started(suppliers, &copy, deadline).await?;
        let operation = match suppliers.settle(&copy, &crate::servers::Change { expires_at: Some(self.expires_at), .. }, request, deadline.left()).await {
            Ok(_) => suppliers.remove(&copy, request).await?.operation,
            Err(error) => {
                let failed = suppliers.require(&copy).await?;
                failed.failure.is_some().ok_or(error)?;
                let failed = Observation { observed: Server { expires_at: Some(self.expires_at), ..failed.observed }, ..failed };
                suppliers.delete(&failed, request).await?
            }
        };
        servers.finish(operation.as_ref(), "remove the copied server", deadline.left()).await
    }

    const fn route(&self) -> Route<'static> {
        match &self.network {
            Some(Network { public: false, .. }) => Route::Private,
            Some(Network { public: true, .. }) | None => Route::Public,
        }
    }

    fn cutoff(&self, copy: &Server) -> Option<Cutoff> {
        let latest = match self.point {
            Point::Latest => copy.created_at?.max(self.since),
            Point::Time(at) => at,
            Point::Backup(_) => self.since,
        };
        Some(Cutoff { earliest: self.since, latest })
    }
}

#[derive(Debug)]
pub struct Copied {
    pub server: Observation<Server>,
    pub connection: Connection,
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

// --- [OPERATIONS] ----------------------------------------------------------------------

async fn started(servers: &dyn Supplier<Server>, copy: &ObjectReference, deadline: Deadline) -> Result<(), ProviderError> {
    let pending = || servers.provider().refuse(&copy.identity.id, Refusal::State("the supplier is still copying it"));
    let observe = async || Ok(if servers.require(copy).await?.is_pending() { ControlFlow::Continue(Pending::from(pending())) } else { ControlFlow::Break(()) });
    deadline.poll(observe, |last| last.unwrap_or_else(pending)).await
}
