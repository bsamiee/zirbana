use core::iter;
use std::borrow::Cow;
use std::collections::{BTreeMap, BTreeSet};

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
use crate::services::{DeliveryMode, Instance, MessageBinding, Share, owned, sender_role};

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
    pub message: Option<&'instance MessageBinding>,
    login: Cow<'instance, str>,
}

impl<P> ServiceBinding<'_, P> {
    #[must_use]
    pub fn credential_name(&self) -> &str { &self.login }

    pub(super) fn connection<'held>(&'held self, app: &'held App, request: &Request, credentials: &BTreeMap<&str, Credential<'held>>) -> Result<Connection<'held>, PlanError> {
        let (login, native_name) = (self.credential_name(), self.share.native_name.as_str());
        let refused = |reason: String| PlanError::unconnected(Subject::from(self.instance.address()), reason);
        let password = |role: &str| match credentials.get(role) {
            Some(Credential::Password(password)) => Ok(*password),
            Some(Credential::Key { .. }) | None => Err(refused(format!("holds no password for `{role}`"))),
        };
        match (request, self.message) {
            (Request::Postgres(_), _) => Ok(Connection::Database { native_name: self.share.object(), login, password: password(login)?, reader: password(&engine_role(login, EngineRole::Reader))? }),
            (Request::Cache(_) | Request::Kv(_), _) => Ok(Connection::Prefix { native_name, password: password(login)? }),
            (Request::Stream(_), _) => Ok(Connection::Stream { native_name, app: app.id.name(), password: password(login)? }),
            (Request::Queue(_) | Request::Receive(_), Some(queue)) => Ok(Connection::Queue { name: &queue.native_name, role: login, database: self.share.object(), password: password(login)? }),
            (Request::Bucket(_), _) => match credentials.get(login) {
                Some(Credential::Key { id, secret }) => Ok(Connection::Bucket { native_name: self.share.object(), id, secret }),
                Some(Credential::Password(_)) | None => Err(refused(format!("holds no access key for `{login}`"))),
            },
            (Request::Queue(_) | Request::Receive(_) | Request::Identity(_) | Request::Process(_), _) => Err(refused(format!("gives no connection value for {}", ServiceKind::from(request)))),
        }
    }
}

#[derive(Debug)]
pub struct Bindings<'definition, P> {
    served: BTreeMap<&'definition Address, (&'definition Instance<P>, &'definition Share)>,
}

impl<'definition, P> Bindings<'definition, P> {
    #[must_use]
    pub fn new(instances: impl IntoIterator<Item = &'definition Instance<P>>) -> Self {
        let shares = instances.into_iter().flat_map(|instance| instance.shares.iter().map(move |share| (instance, share)));
        let served = shares.flat_map(|held @ (_, share)| {
            let stored = share.kind.messages().filter(|message| matches!(message.delivery, DeliveryMode::Stored { .. }));
            iter::once(&share.owner).chain(stored.map(|message| &message.name)).map(move |address| (address, held))
        });
        Self { served: served.collect() }
    }

    #[must_use]
    pub fn work_database(&self, owner: &Address) -> Option<(&'definition Instance<P>, &'definition Share)> {
        self.served.get(owner).copied().filter(|(_, share)| share.kind.messages().any(|message| message.name == *owner))
    }

    #[must_use]
    pub fn transfer_counts(&self) -> BTreeMap<&'definition Address, usize> {
        let transfers = self.served.values().flat_map(|&(_, share)| {
            let forwarded = share.kind.messages().filter(|message| matches!(message.delivery, DeliveryMode::Forwarded(_)));
            forwarded.filter_map(move |message| Some([&share.owner, &self.work_database(&message.name)?.1.owner]))
        });
        let ends = transfers.collect::<BTreeSet<_>>().into_iter().flatten();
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
        match request {
            Request::Process(reference) => Ok(Binding::Process(reference)),
            _ => self.service(app, key, request).map(Binding::Service),
        }
    }

    fn service(&self, app: &App, key: &Key, request: &Request) -> Result<ServiceBinding<'definition, P>, PlanError> {
        let held = |owner: &Address| self.served.get(owner).copied().ok_or_else(|| PlanError::Unbound { owner: owner.clone() });
        let (address, sender) = (request.address(&app.id, key), owned(app, key, request));
        let home = held(&address)?;
        let message = home.1.kind.messages().find(|message| message.name == address);
        let granted = message.and_then(|message| match &message.delivery {
            DeliveryMode::Stored { senders, .. } => senders.contains_key(&sender).then(|| sender_role(&sender)),
            DeliveryMode::Forwarded(_) => None,
        });
        let (instance, share) = match (request.queue_role(), &granted) {
            (Some(Role::Sender), None) => {
                let database = app.publishing_database(key).map_err(|refused| PlanError::Refused(NEVec::new(refused)))?.and_then(|database| app.address(database));
                held(&database.unwrap_or(sender))?
            }
            _ => home,
        };
        Ok(ServiceBinding { instance, share, message, login: granted.map_or(Cow::Borrowed(share.native_name.as_str()), Cow::Owned) })
    }
}
