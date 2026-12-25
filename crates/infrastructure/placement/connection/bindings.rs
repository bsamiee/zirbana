use core::borrow::Borrow;
use std::collections::BTreeMap;

use itertools::Itertools;
use nonempty_collections::NEVec;
use zirbana::app::App;
use zirbana::errors::Subject;
use zirbana::hosting::ServiceKind;
use zirbana::names::Key;
use zirbana::reference::{Address, ProcessReference};
use zirbana::resource::Request;
use zirbana::resource::queue::Role;

use super::{Connection, Credential};
use crate::PlanError;
use crate::postgres::{EngineRole, engine_role};
use crate::services::{DeliveryMode, Instance, Share, owned, resource_name};

// --- [TYPES] ---------------------------------------------------------------------------

#[derive(Debug)]
pub enum Binding<'definition, P> {
    Service(ServiceBinding<'definition, P>),
    Process(&'definition ProcessReference),
}

#[derive(Debug)]
pub struct ServiceBinding<'instance, P> {
    pub instance: &'instance Instance<P>,
    pub share: &'instance Share,
    queue: Option<QueueBinding>,
}

impl<P> ServiceBinding<'_, P> {
    #[must_use]
    pub fn credential_name(&self) -> &str { self.queue.as_ref().and_then(|queue| queue.role.as_deref()).unwrap_or(&self.share.native_name) }

    pub(super) fn connection<'held>(&'held self, app: &'held App, request: &Request, credentials: &BTreeMap<&str, Credential<'held>>) -> Result<Connection<'held>, PlanError> {
        let (login, native_name) = (self.credential_name(), self.share.native_name.as_str());
        let absent = |role: &str| PlanError::unconnected(Subject::from(self.instance.address()), format!("holds no credential for `{role}`"));
        let password = |role: &str| if let Some(Credential::Password(password)) = credentials.get(role) { Ok(*password) } else { Err(absent(role)) };
        Ok(match (request, &self.queue) {
            (Request::Postgres(_), _) => Connection::Database { native_name: self.share.object(), login, password: password(login)?, reader: password(&engine_role(login, EngineRole::Reader))? },
            (Request::Cache(_) | Request::Kv(_), _) => Connection::Prefix { native_name, password: password(login)? },
            (Request::Stream(_), _) => Connection::Stream { native_name, app: app.id.name(), password: password(login)? },
            (_, Some(QueueBinding { name, .. })) => Connection::Queue { name, role: login, database: native_name, password: password(login)? },
            _ if let Some(Credential::Key { id, secret }) = credentials.get(login) => Connection::Bucket { native_name: self.share.object(), id, secret },
            _ => return Err(absent(login)),
        })
    }
}

#[derive(Debug)]
struct QueueBinding {
    name: String,
    role: Option<String>,
}

#[derive(Debug)]
pub struct Bindings<'definition, P> {
    holders: BTreeMap<&'definition Address, (&'definition Instance<P>, &'definition Share)>,
    homes: BTreeMap<&'definition Address, (&'definition Instance<P>, &'definition Share)>,
}

impl<'definition, P> Bindings<'definition, P> {
    #[must_use]
    pub fn new<I: Borrow<Instance<P>>>(instances: &'definition [I]) -> Self {
        let shares = instances.iter().map(Borrow::borrow).flat_map(|instance| instance.shares.iter().map(move |share| (instance, share)));
        let stored = shares.clone().flat_map(|held @ (_, share)| {
            let stored = share.kind.messages().filter(|message| matches!(message.delivery, DeliveryMode::Stored { .. }));
            stored.map(move |message| (&message.name, held))
        });
        let homes = stored.collect();
        Self { holders: shares.map(|held @ (_, share)| (&share.owner, held)).collect(), homes }
    }

    #[must_use]
    pub fn work_database(&self, owner: &Address) -> Option<(&'definition Instance<P>, &'definition Share)> { self.homes.get(owner).copied() }

    #[must_use]
    pub fn transfer_counts(&self) -> BTreeMap<&'definition Address, usize> {
        let transfers = self.holders.values().flat_map(|(_, share)| {
            let forwarded = share.kind.messages().filter(|message| matches!(message.delivery, DeliveryMode::Forwarded(_)));
            forwarded.filter_map(|message| Some((&share.owner, &self.homes.get(&message.name)?.1.owner)))
        });
        let ends = transfers.sorted_unstable().dedup().flat_map(<[_; 2]>::from);
        ends.sorted_unstable().dedup_with_count().map(|(count, owner)| (owner, count)).collect()
    }

    pub fn resolve(
        &self,
        app: &'definition App,
    ) -> impl ExactSizeIterator<Item = (&'definition Key, zirbana::resource::connection::Connection<'definition>, Result<Binding<'definition, P>, PlanError>)> {
        app.connections().map(move |(key, need)| {
            let binding = self.bind(app, key, need.request);
            (key, need, binding)
        })
    }

    pub fn get(&self, app: &'definition App, key: &Key) -> Result<Option<Binding<'definition, P>>, PlanError> { app.resources.get(key).map(|request| self.bind(app, key, request)).transpose() }

    pub(super) fn bind(&self, app: &App, key: &Key, request: &'definition Request) -> Result<Binding<'definition, P>, PlanError> {
        let owner = request.address(&app.id, key);
        let (holder, queue) = match (request, request.queue_role()) {
            (Request::Process(reference), _) => return Ok(Binding::Process(reference)),
            (_, None) => (owner, None),
            (_, Some(role)) => {
                let absent = || PlanError::unconnected(Subject::from(owner.clone()), "has no home database in this plan");
                let (_, home) = self.work_database(&owner).ok_or_else(absent)?;
                let name = home.kind.messages().find(|message| message.name == owner).ok_or_else(absent)?.native_name.clone();
                let outbox = (role == Role::Sender)
                    .then(|| app.publishing_database(key))
                    .transpose()
                    .map_err(|refused| PlanError::Refused(NEVec::new(refused)))?
                    .flatten()
                    .and_then(|database| app.address(database));
                let role = (role == Role::Sender && outbox.is_none()).then(|| resource_name(&owned(app, key, request), ServiceKind::RelationalDatabase));
                (outbox.unwrap_or_else(|| home.owner.clone()), Some(QueueBinding { name, role }))
            }
        };
        let &(instance, share) = self.holders.get(&holder).ok_or(PlanError::Unbound { owner: holder })?;
        Ok(Binding::Service(ServiceBinding { instance, share, queue }))
    }
}
