use std::collections::BTreeMap;

use itertools::Itertools;
use zirbana::app::App;
use zirbana::names::Key;
use zirbana::reference::{Address, ProcessReference};
use zirbana::resource::Request;
use zirbana::resource::connection::Connection;
use zirbana::resource::queue::Role;

use crate::PlanError;
use crate::services::{Instance, MessageBinding, Share, owned, sender_role};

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
    served: BTreeMap<&'definition Address, Option<(&'definition Instance<P>, &'definition Share)>>,
}

impl<'definition, P> Bindings<'definition, P> {
    #[must_use]
    pub fn new(instances: impl IntoIterator<Item = &'definition Instance<P>>) -> Self {
        let shares = instances.into_iter().flat_map(|instance| instance.shares.iter().map(move |share| (instance, share)));
        let served = shares.flat_map(|held @ (_, share)| share.sources().unique().map(move |address| (address, held)));
        let mut homes = BTreeMap::new();
        for (address, held) in served {
            homes.entry(address).and_modify(|home| *home = None).or_insert(Some(held));
        }
        Self { served: homes }
    }

    #[must_use]
    pub fn work_database(&self, owner: &Address) -> Option<(&'definition Instance<P>, &'definition Share)> {
        self.served.get(owner).copied().flatten().filter(|(_, share)| share.kind.received().any(|(message, _)| message.name == *owner))
    }

    pub fn resolve(&self, app: &'definition App) -> impl ExactSizeIterator<Item = (&'definition Key, Connection<'definition>, Result<Binding<'definition, P>, PlanError>)> {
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
        let address = request.address(&app.id, key);
        let owner = source(app, key, request);
        let sender = (request.queue_role() == Some(Role::Sender) && owner == address).then(|| sender_role(&owned(app, key, request)));
        let (instance, share) = match self.served.get(&owner) {
            Some(Some(held)) => Ok(*held),
            Some(None) => Err(PlanError::unconnected(owner.into(), "has more than one service binding")),
            None => Err(PlanError::Unbound { owner }),
        }?;
        let message = share.kind.messages().find(|message| message.name == address);
        Ok(ServiceBinding { instance, share, message, sender })
    }
}

pub(crate) fn source(app: &App, key: &Key, request: &Request) -> Address {
    let outbox = request.queue_role().filter(|role| *role == Role::Sender).and_then(|_| app.publishing_database(key));
    outbox.and_then(|database| app.address(database)).unwrap_or_else(|| request.address(&app.id, key))
}
