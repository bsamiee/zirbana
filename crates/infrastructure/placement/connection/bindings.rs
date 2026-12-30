use core::iter;
use std::collections::HashMap;

use itertools::{Either, Itertools};
use nonempty_collections::NEVec;
use secrecy::SecretString;
use zirbana::app::App;
use zirbana::errors::grouped;
use zirbana::names::{Key, VariableName};
use zirbana::overrides::{self, ExternalEndpoint};
use zirbana::reference::{Address, ProcessReference, RecordedAddress};
use zirbana::resource::Request;
use zirbana::resource::connection::{Connection, Property};
use zirbana::values::View;

use super::Servers;
use crate::PlanError;
use crate::errors::UnconnectedReason;
use crate::services::{Instance, MessageBinding, ResourceRequest, ServicePlacement, Share};

// --- [TYPES] ---------------------------------------------------------------------------

#[derive(Debug)]
pub enum Binding<'definition, P> {
    Service(ServiceBinding<'definition, P>),
    Process(&'definition ProcessReference),
    Endpoint(&'definition ExternalEndpoint),
    Granted(&'definition RecordedAddress),
}

#[derive(Debug)]
pub struct ServiceBinding<'definition, P> {
    pub instance: &'definition Instance<P>,
    pub share: &'definition Share,
    pub message: Option<&'definition MessageBinding>,
    pub principal: &'definition Address,
    pub login: &'definition str,
}

impl<P> Clone for ServiceBinding<'_, P> {
    fn clone(&self) -> Self { *self }
}

impl<P> Copy for ServiceBinding<'_, P> {}

impl<'definition, P> ServiceBinding<'definition, P> {
    fn all(instance: &'definition Instance<P>, share: &'definition Share) -> impl Iterator<Item = Self> {
        let own = Self { instance, share, message: None, principal: &share.owner, login: &share.native_name };
        let messages = share.kind.messages().flat_map(move |message| {
            let owned = Self { message: Some(message), ..own };
            iter::chain([owned], message.delivery.senders().map(move |(principal, sender)| Self { principal, login: &sender.role, ..owned }))
        });
        iter::chain([own], messages)
    }
}

#[derive(Debug)]
pub struct Bindings<'definition, P> {
    logins: HashMap<(&'definition Address, Option<&'definition Address>), ServiceBinding<'definition, P>>,
    homes: HashMap<&'definition Address, (&'definition Instance<P>, &'definition Share)>,
}

impl<'definition, P> Bindings<'definition, P> {
    #[must_use]
    pub fn new(instances: impl IntoIterator<Item = &'definition Instance<P>>) -> Self {
        let shares = instances.into_iter().flat_map(|instance| instance.shares.iter().map(move |share| (instance, share))).collect_vec();
        let logins = shares.iter().flat_map(|&(instance, share)| ServiceBinding::all(instance, share));
        let stored = shares.iter().flat_map(|&home| home.1.kind.messages().filter(|message| message.delivery.is_stored()).map(move |message| (&message.name, home)));
        Self { logins: logins.map(|binding| ((binding.principal, binding.message.map(|message| &message.name)), binding)).collect(), homes: stored.collect() }
    }

    #[must_use]
    pub fn home(&self, message: &Address) -> Option<(&'definition Instance<P>, &'definition Share)> { self.homes.get(message).copied() }

    pub fn resolve(&self, view: View<'definition>, app: &'definition App) -> impl ExactSizeIterator<Item = (&'definition Key, Connection<'definition>, Result<Binding<'definition, P>, PlanError>)> {
        app.connections().map(move |(key, connection)| {
            let binding = self.bind(view, ResourceRequest { app, key, request: connection.request });
            (key, connection, binding)
        })
    }

    pub fn get(&self, view: View<'definition>, app: &'definition App, key: &Key) -> Result<Option<Binding<'definition, P>>, PlanError> {
        app.resources.get_key_value(key).map(|(key, request)| self.bind(view, ResourceRequest { app, key, request })).transpose()
    }

    fn bind(&self, view: View<'definition>, request: ResourceRequest<'definition>) -> Result<Binding<'definition, P>, PlanError> {
        match (view.binding(request.app, request.key), request.request) {
            (Some((_, overrides::Binding::Endpoint(endpoint))), _) => Ok(Binding::Endpoint(endpoint)),
            (Some((_, overrides::Binding::Granted(contract))), _) => Ok(Binding::Granted(contract)),
            (Some((_, overrides::Binding::Existing(_) | overrides::Binding::Adopt(_))) | None, Request::Process(reference)) => Ok(Binding::Process(reference)),
            (Some((_, overrides::Binding::Existing(_) | overrides::Binding::Adopt(_))) | None, _) => {
                let (principal, message) = (request.principal(), request.message());
                let service = self.logins.get(&(&principal, message.as_ref())).copied();
                service.map(Binding::Service).ok_or_else(|| PlanError::Unbound { owner: request.address() })
            }
        }
    }
}

// --- [OPERATIONS] ----------------------------------------------------------------------

impl<'definition, P: ServicePlacement> Bindings<'definition, P> {
    pub fn connect(&self, view: View<'definition>, app: &'definition App, servers: &Servers<'_>) -> Result<Vec<(VariableName, SecretString)>, NEVec<PlanError>> {
        let connections = self.resolve(view, app).map(|(_, connection, binding)| -> Result<Vec<_>, PlanError> {
            let binding = binding?;
            let values = connection.fields.into_iter().filter_map(|field| servers.value(app, &binding, field.property).transpose().map(|value| Ok((field.variable, value?))));
            values.collect()
        });
        let (values, refused): (Vec<_>, Vec<_>) = connections.partition_result();
        let (unissued, others): (Vec<_>, Vec<_>) = refused.into_iter().partition_map(|error| match error {
            PlanError::Unissued { producer, values } => Either::Left((producer, values)),
            error => Either::Right(error),
        });
        let unissued = grouped(unissued).into_iter().map(|(producer, values)| PlanError::Unissued { producer, values });
        NEVec::try_from_vec(others.into_iter().chain(unissued).collect()).map_or_else(|| Ok(values.into_iter().flatten().collect()), Err)
    }

    pub fn field(&self, view: View<'definition>, app: &'definition App, (key, property): (&Key, Property), servers: &Servers<'_>) -> Result<Option<SecretString>, PlanError> {
        let has_property = app.connection(key).is_some_and(|connection| connection.fields.iter().any(|field| field.property == property));
        let binding = self.get(view, app, key)?.filter(|_| has_property).ok_or_else(|| {
            let resource = app.address(key).unwrap_or_else(|| (&app.id).into());
            PlanError::unconnected(resource.into(), UnconnectedReason::Property(property))
        })?;
        servers.value(app, &binding, property)
    }
}
