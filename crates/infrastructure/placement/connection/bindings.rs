use std::collections::HashMap;

use itertools::Itertools;
use zirbana::app::App;
use zirbana::names::Key;
use zirbana::overrides::{self, ExternalEndpoint};
use zirbana::reference::{Address, Kind, ProcessReference, RecordedAddress};
use zirbana::resource::Request;
use zirbana::resource::connection::Connection;
use zirbana::resource::queue::Role;
use zirbana::values::View;

use crate::PlanError;
use crate::services::{Instance, MessageBinding, Share, owned};

// --- [TYPES] ---------------------------------------------------------------------------

#[derive(Debug)]
pub enum Binding<'definition, P> {
    Service(ServiceBinding<'definition, P>),
    Process(&'definition ProcessReference),
    Endpoint(&'definition ExternalEndpoint),
    Granted(&'definition RecordedAddress),
}

#[derive(Debug)]
pub struct ServiceBinding<'instance, P> {
    pub instance: &'instance Instance<P>,
    pub share: &'instance Share,
    pub message: Option<&'instance MessageBinding>,
    credential: (&'instance Address, &'instance str),
}

impl<'instance, P> ServiceBinding<'instance, P> {
    #[must_use]
    pub const fn credential_owner(&self) -> &'instance Address { self.credential.0 }

    #[must_use]
    pub const fn credential_name(&self) -> &'instance str { self.credential.1 }
}

#[derive(Debug)]
pub struct Bindings<'definition, P> {
    served: HashMap<&'definition Address, Option<(&'definition Instance<P>, &'definition Share)>>,
}

impl<'definition, P> Bindings<'definition, P> {
    #[must_use]
    pub fn new(instances: impl IntoIterator<Item = &'definition Instance<P>>) -> Self {
        let shares = instances.into_iter().flat_map(|instance| instance.shares.iter().map(move |share| (instance, share)));
        let served = shares.flat_map(|held @ (_, share)| share.sources().unique().map(move |address| (address, Some(held))));
        Self { served: served.into_grouping_map().reduce(|_, _, _| None) }
    }

    #[must_use]
    pub fn work_database(&self, owner: &Address) -> Option<(&'definition Instance<P>, &'definition Share)> {
        self.served.get(owner).copied().flatten().filter(|(_, share)| share.kind.received().any(|(message, _)| message.name == *owner))
    }

    pub fn resolve(&self, view: View<'definition>, app: &'definition App) -> impl ExactSizeIterator<Item = (&'definition Key, Connection<'definition>, Result<Binding<'definition, P>, PlanError>)> {
        app.connections().map(move |(key, need)| {
            let binding = self.bind(view, app, (key, need.request));
            (key, need, binding)
        })
    }

    pub fn get(&self, view: View<'definition>, app: &'definition App, key: &Key) -> Result<Option<Binding<'definition, P>>, PlanError> {
        app.resources.get(key).map(|request| self.bind(view, app, (key, request))).transpose()
    }

    pub(super) fn bind(&self, view: View<'definition>, app: &App, (key, request): (&Key, &'definition Request)) -> Result<Binding<'definition, P>, PlanError> {
        match (view.binding(app, key), request) {
            (Some((_, overrides::Binding::Endpoint(endpoint))), _) => Ok(Binding::Endpoint(endpoint)),
            (Some((_, overrides::Binding::Granted(contract))), _) => Ok(Binding::Granted(contract)),
            (Some((_, overrides::Binding::Existing(_) | overrides::Binding::Adopt(_))) | None, Request::Process(reference)) => Ok(Binding::Process(reference)),
            (Some((_, overrides::Binding::Existing(_) | overrides::Binding::Adopt(_))) | None, _) => self.service(app, key, request).map(Binding::Service),
        }
    }

    fn service(&self, app: &App, key: &Key, request: &Request) -> Result<ServiceBinding<'definition, P>, PlanError> {
        let owner = source(app, key, request);
        let (instance, share) = match self.served.get(&owner) {
            Some(Some(held)) => *held,
            Some(None) => return Err(PlanError::unconnected(owner.into(), "has more than one service binding")),
            None => return Err(PlanError::Unbound { owner }),
        };
        let message = |address| share.kind.messages().find(|message| message.name == address).ok_or(PlanError::Unbound { owner: address });
        let login = (&share.owner, share.native_name.as_str());
        let (message, credential) = match (request.queue_role(), owner.kind()) {
            (Some(Role::Sender), Kind::Database) => (Some(message(request.address(&app.id, key))?), login),
            (Some(Role::Sender), _) => {
                let queue = message(owner)?;
                let publisher = owned(app, key, request);
                let (address, sender) = queue.delivery.senders().and_then(|senders| senders.get_key_value(&publisher)).ok_or(PlanError::Unbound { owner: publisher })?;
                (Some(queue), (address, sender.role.as_str()))
            }
            (_, Kind::Queue | Kind::Stream) => (Some(message(owner)?), login),
            _ => (None, login),
        };
        Ok(ServiceBinding { instance, share, message, credential })
    }
}

// --- [OPERATIONS] ----------------------------------------------------------------------

pub(crate) fn source(app: &App, key: &Key, request: &Request) -> Address {
    let outbox = request.queue_role().filter(|role| *role == Role::Sender).and_then(|_| app.publishing_database(key));
    outbox.and_then(|database| app.address(database)).unwrap_or_else(|| request.address(&app.id, key))
}
