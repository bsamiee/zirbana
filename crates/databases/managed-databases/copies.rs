use core::{num::NonZero, time::Duration};
use std::collections::{BTreeMap, BTreeSet};

use jiff::Timestamp;
use secrecy::SecretString;
use serde::{Deserialize, Serialize};
use uuid::Uuid;
use zirbana_accounts::{Deadline, ObjectReference, Observation, ProviderError, Refusal, Supplier};

use crate::servers::{Access, Administrator, Capacity, Change, CopyMethod, Copying, Network, Origin, Point, Request, Route, Server, Source};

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
    pub async fn prepare(servers: &dyn Access, source: &ObjectReference, point: Point) -> Result<Self, ProviderError> {
        let (provider, id) = (servers.provider(), &source.identity.id);
        let server = (servers as &dyn Supplier<Server>).require(source).await?;
        server.observed.administrator.as_ref().ok_or_else(|| provider.refuse(id, Refusal::State("its supplier names no administrator, so nobody could sign in to a copy")))?;
        let copying = servers.copying(&server, &point)?;
        let (point, since) = match point {
            Point::Latest => servers.latest(&server).await?,
            Point::Time(at) => {
                let window = servers.window(&server).await?;
                let refuse = |refusal| provider.refuse(format_args!("{id} at {at}"), refusal);
                (at >= *window.start()).ok_or_else(|| refuse(Refusal::Invalid("the server keeps no log of that time")))?;
                (at <= *window.end()).ok_or_else(|| refuse(Refusal::State("the log of the server does not reach that time yet")))?;
                (Point::Time(at), at)
            }
            Point::Backup(name) => {
                let backup = servers.backups(id).await?.into_iter().find(|backup| backup.id == name);
                let backup = backup.ok_or_else(|| provider.refuse(&name, Refusal::Invalid("the server has no such backup")))?;
                backup.ready.ok_or_else(|| provider.refuse(&name, Refusal::State("the backup is not ready yet")))?;
                (Point::Backup(name), backup.created_at.ok_or_else(|| ProviderError::incomplete(provider, backup.id))?)
            }
        };
        let parameters = servers.parameters(&server).await?;
        let Server { capacity, network, sources, .. } = server.observed;
        let capacity = capacity.ok_or_else(|| ProviderError::incomplete(provider, id))?;
        let sources = sources.filter(|_| copying.method != CopyMethod::Branch);
        Ok(Self { source: source.clone(), point, since, copying, capacity, network, sources, parameters, expires_at: None })
    }

    pub fn temporary(self, servers: &dyn Access, expires_at: Timestamp) -> Result<Self, ProviderError> {
        let left = expires_at.duration_since(Timestamp::now());
        let refuse = |refusal| servers.provider().refuse(format_args!("a copy of {} until {expires_at}", self.source.identity.id), refusal);
        left.is_positive().ok_or_else(|| refuse(Refusal::State("it would end before it is made")))?;
        self.copying.lifetime.is_none_or(|longest| left <= longest).ok_or_else(|| refuse(Refusal::Unsupported("its supplier keeps no copy for that long")))?;
        Ok(Self { capacity: Capacity { nodes: Some(NonZero::<u32>::MIN), ..self.capacity }, expires_at: Some(expires_at), ..self })
    }

    #[must_use]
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

    #[must_use]
    pub const fn firewall<'order>(&'order self, copy: &'order ObjectReference) -> &'order ObjectReference {
        match self.copying.method {
            CopyMethod::Branch => &self.source,
            CopyMethod::Clone | CopyMethod::Restore => copy,
        }
    }

    pub async fn complete(&self, servers: &dyn Access, copy: &ObjectReference, password: Option<&SecretString>, request: Uuid, within: Duration) -> Result<Copied, ProviderError> {
        let (suppliers, deadline) = (servers as &dyn Supplier<Server>, Deadline::after(within));
        let change = self.request(&copy.identity.id).change(servers.capabilities());
        let server = suppliers.settle(copy, &change, request, deadline.left()).await?;
        servers.configure(&server, &self.parameters, request, deadline.left()).await?;
        let cutoff = self.cutoff(&server.observed).ok_or_else(|| ProviderError::incomplete(servers.provider(), &copy.identity.id))?;
        let administrator = servers.issue_administrator(copy, self.route(), password, request, deadline.left()).await?;
        Ok(Copied { server, administrator, cutoff })
    }

    pub async fn discard(&self, servers: &dyn Access, name: &str, owner: Uuid, request: Uuid, within: Duration) -> Result<(), ProviderError> {
        let (suppliers, deadline) = (servers as &dyn Supplier<Server>, Deadline::after(within));
        let Some(server) = suppliers.recover(&self.request(name), owner).await?.object(suppliers.provider())? else { return Ok(()) };
        let copy = suppliers.record(&server, Some(owner)).await?;
        let expires_at = self.expires_at.or((self.copying.method != CopyMethod::Branch).then_some(self.since));
        let erase = async |failed: Observation<Server>| suppliers.delete(&Observation { observed: Server { expires_at, ..failed.observed }, ..failed }, request).await;
        let operation = match server.failure {
            Some(_) => erase(server).await?,
            None => match suppliers.settle(&copy, &Change { expires_at, .. }, request, deadline.left()).await {
                Ok(_) => suppliers.remove(&copy, request).await?.operation,
                Err(error) => {
                    let failed = suppliers.require(&copy).await?;
                    failed.failure.is_some().ok_or(error)?;
                    erase(failed).await?
                }
            },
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
