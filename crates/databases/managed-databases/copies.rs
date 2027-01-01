use core::{num::NonZero, ops::RangeInclusive, time::Duration};
use std::collections::{BTreeMap, BTreeSet};

use jiff::Timestamp;
use serde::{Deserialize, Serialize};
use uuid::Uuid;
use zirbana_accounts::{Condition, Deadline, ObjectReference, Observation, ProviderError, Refusal, Supplier, gone};

use crate::client::{Access, ServerClient};
use crate::servers::{Capacity, Change, CopyMethod, Copying, Network, Origin, Point, Request, Route, Server, Source};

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
    pub async fn prepare(source: &ServerClient, point: Point, expires_at: Option<Timestamp>) -> Result<Self, ProviderError> {
        let ServerClient { service, reference, server, .. } = source;
        let (provider, id) = (service.provider(), &server.identity.id);
        source.require_administrator()?;
        let copying = service.copying(server, &point)?;
        let now = Timestamp::now();
        let expires_at = expires_at.map(|end| copying.lifetime.map_or(end, |longest| end.min(now + longest)));
        expires_at.is_none_or(|end| end > now).ok_or_else(|| provider.refuse(format_args!("a copy of {id}"), Refusal::State("it would end before it is made")))?;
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
        let capacity = Capacity { nodes: expires_at.map_or(capacity.nodes, |_| Some(NonZero::<u32>::MIN)), ..capacity };
        let sources = sources.clone().filter(|_| copying.method != CopyMethod::Branch);
        Ok(Self { source: reference.clone(), point, since, copying, capacity, network: network.clone(), sources, parameters, expires_at })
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

    pub async fn complete(&self, copy: ServerClient, request: Uuid, within: Duration) -> Result<Copied, ProviderError> {
        let deadline = Deadline::after(within);
        let firewall = (self.copying.method == CopyMethod::Branch).then(|| self.source.clone());
        let copy = ServerClient { firewall, ..copy.change(&self.request(&copy.reference.identity.id).change(), request, deadline.left()).await? };
        let ServerClient { service, server, .. } = &copy;
        service.configure(server, &self.parameters, request, deadline.left()).await?;
        let latest = match self.point {
            Point::Latest => server.observed.created_at.ok_or_else(|| ProviderError::incomplete(service.provider(), &server.identity.id))?.max(self.since),
            Point::Time(at) => at,
            Point::Backup(_) => self.since,
        };
        let route = if self.network.as_ref().is_some_and(|network| !network.public) { Route::Private } else { Route::Public };
        let administrator = copy.issue_administrator(route, request, deadline.left()).await?;
        Ok(Copied { client: copy, administrator, cutoff: self.since..=latest })
    }

    pub async fn discard(&self, servers: &dyn Supplier<Server>, copy: &ObjectReference, request: Uuid, within: Duration) -> Result<(), ProviderError> {
        let deadline = Deadline::after(within);
        copy.owner.ok_or_else(|| servers.provider().refuse(&copy.identity.id, Refusal::Invalid("its reference names no request that ordered it")))?;
        let Some(server) = servers.recorded(copy).await? else { return Ok(()) };
        let expires_at = self.expires_at.or((self.copying.method != CopyMethod::Branch).then_some(self.since));
        let server = match server.condition {
            Condition::Leaving => return Ok(()),
            Condition::Failed(_) => server,
            Condition::Ready | Condition::Pending => match servers.change(copy, &Change { expires_at, ..Change::default() }, request, deadline.left()).await {
                Ok(server) => server,
                Err(error) => {
                    let server = servers.require(copy).await?;
                    server.failure().is_some().ok_or(error)?;
                    server
                }
            },
        };
        let ending = Observation { observed: Server { expires_at, ..server.observed }, ..server };
        let removal = gone(servers.delete(&ending, request).await)?;
        servers.finish(&removal, "remove the copied server", deadline.left()).await
    }
}

#[derive(Debug)]
pub struct Copied {
    pub client: ServerClient,
    pub administrator: Access,
    pub cutoff: RangeInclusive<Timestamp>,
}
