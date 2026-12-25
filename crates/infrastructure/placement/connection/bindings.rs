use core::iter;
use std::collections::{BTreeMap, BTreeSet};

use itertools::Itertools;
use nonempty_collections::NEVec;
use zirbana::app::App;
use zirbana::names::Key;
use zirbana::reference::{Address, ProcessReference};
use zirbana::resource::Request;
use zirbana::resource::connection::Connection;
use zirbana::resource::queue::Role;

use crate::PlanError;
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
    sender: Option<String>,
}

impl<P> ServiceBinding<'_, P> {
    #[must_use]
    pub fn credential_name(&self) -> &str { self.sender.as_deref().unwrap_or(&self.share.native_name) }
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
            iter::chain([&share.owner], stored.map(|message| &message.name)).map(move |address| (address, held))
        });
        Self { served: served.collect() }
    }

    #[must_use]
    pub fn work_database(&self, owner: &Address) -> Option<(&'definition Instance<P>, &'definition Share)> {
        self.served.get(owner).copied().filter(|(_, share)| share.kind.messages().any(|message| message.name == *owner))
    }

    #[must_use]
    pub fn transfer_counts(&self) -> BTreeMap<&'definition Address, usize> {
        let homes = self.served.values().flat_map(|&(_, share)| share.kind.messages().filter_map(move |message| Some([&share.owner, &self.served.get(&message.name)?.1.owner])));
        let transfers = homes.filter(|[outbox, home]| outbox != home).collect::<BTreeSet<_>>();
        transfers.into_iter().flatten().sorted_unstable().dedup_with_count().map(|(count, owner)| (owner, count)).collect()
    }

    pub fn resolve(&self, app: &'definition App) -> impl ExactSizeIterator<Item = (&'definition Key, Connection<'definition>, Result<Binding<'definition, P>, PlanError>)> {
        app.connections().map(move |(key, need)| {
            let binding = self.bind(app, key, need.request);
            (key, need, binding)
        })
    }

    pub fn get(&self, app: &'definition App, key: &Key) -> Result<Option<Binding<'definition, P>>, PlanError> { app.resources.get(key).map(|request| self.bind(app, key, request)).transpose() }

    fn bind(&self, app: &App, key: &Key, request: &'definition Request) -> Result<Binding<'definition, P>, PlanError> {
        match request {
            Request::Process(reference) => Ok(Binding::Process(reference)),
            _ => self.service(app, key, request).map(Binding::Service),
        }
    }

    fn service(&self, app: &App, key: &Key, request: &Request) -> Result<ServiceBinding<'definition, P>, PlanError> {
        let address = request.address(&app.id, key);
        let database = app.publishing_database(key).map_err(|refused| PlanError::Refused(NEVec::new(refused)))?.and_then(|database| app.address(database));
        let (owner, sender) = match (request.queue_role(), database) {
            (Some(Role::Sender), Some(outbox)) => (outbox, None),
            (Some(Role::Sender), None) => (address.clone(), Some(sender_role(&owned(app, key, request)))),
            (Some(Role::Private | Role::Receiver) | None, _) => (address.clone(), None),
        };
        let &(instance, share) = self.served.get(&owner).ok_or(PlanError::Unbound { owner })?;
        let message = share.kind.messages().find(|message| message.name == address);
        Ok(ServiceBinding { instance, share, message, sender })
    }
}
