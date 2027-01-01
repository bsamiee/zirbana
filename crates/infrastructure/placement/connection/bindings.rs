use core::iter;
use std::collections::HashMap;

use itertools::{Either, Itertools};
use nonempty_collections::NEVec;
use secrecy::SecretString;
use zirbana::View;
use zirbana::app::App;
use zirbana::errors::grouped;
use zirbana::names::VariableName;
use zirbana::overrides::{self, ExternalEndpoint};
use zirbana::reference::{Address, ProcessReference, RecordedAddress};
use zirbana::resource::Request;
use zirbana::resource::connection::{Connection, Property};

use super::Servers;
use crate::PlanError;
use crate::errors::UnconnectedReason;
use crate::services::{Instance, MessageBinding, ServicePlacement, Share};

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

#[derive(Debug)]
pub struct Bindings<'definition, P> {
    logins: HashMap<(&'definition Address, Option<&'definition Address>), ServiceBinding<'definition, P>>,
}

impl<'definition, P> Bindings<'definition, P> {
    pub fn new(instances: impl IntoIterator<Item = &'definition Instance<P>>) -> Self {
        let shares = instances.into_iter().flat_map(|instance| instance.shares.iter().map(move |share| (instance, share)));
        let logins = shares.flat_map(|(instance, share)| {
            let own = ServiceBinding { instance, share, message: None, principal: &share.owner, login: &share.native_name };
            let messages = share.kind.messages().flat_map(move |message| {
                let owned = ServiceBinding { message: Some(message), ..own };
                iter::chain([owned], message.delivery.senders().map(move |(principal, sender)| ServiceBinding { principal, login: &sender.role, ..owned }))
            });
            iter::chain([own], messages)
        });
        Self { logins: logins.map(|binding| ((binding.principal, binding.message.map(|message| &message.name)), binding)).collect() }
    }

    pub fn resolve(&self, view: &View<'definition>, app: &'definition App) -> impl ExactSizeIterator<Item = (Connection<'definition>, Result<Binding<'definition, P>, PlanError>)> {
        app.connections().map(move |connection| (connection, self.get(view, connection)))
    }

    pub fn get(&self, view: &View<'definition>, connection: Connection<'definition>) -> Result<Binding<'definition, P>, PlanError> {
        match (view.binding(connection), connection.request) {
            (Some((_, overrides::Binding::Endpoint(endpoint))), _) => Ok(Binding::Endpoint(endpoint)),
            (Some((_, overrides::Binding::Granted(contract))), _) => Ok(Binding::Granted(contract)),
            (Some((_, overrides::Binding::Existing(_) | overrides::Binding::Adopt(_))) | None, Request::Process(reference)) => Ok(Binding::Process(reference)),
            (Some((_, overrides::Binding::Existing(_) | overrides::Binding::Adopt(_))) | None, _) => {
                let (principal, message) = (connection.principal(), (!connection.request.capabilities().is_empty()).then(|| connection.address()));
                let service = self.logins.get(&(&principal, message.as_ref())).copied();
                service.map(Binding::Service).ok_or_else(|| PlanError::Unbound { owner: connection.address() })
            }
        }
    }
}

impl<'definition, P: ServicePlacement> Bindings<'definition, P> {
    pub fn connect(&self, view: &View<'definition>, app: &'definition App, servers: &Servers<'_>) -> Result<Vec<(VariableName, SecretString)>, NEVec<PlanError>> {
        let connections = self.resolve(view, app).map(|(connection, binding)| -> Result<Vec<_>, PlanError> {
            let binding = binding?;
            let values = connection.fields().filter_map(|field| servers.value(app, &binding, field.property).transpose().map(|value| Ok((field.variable, value?))));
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

    pub fn field(&self, view: &View<'definition>, connection: Connection<'definition>, property: Property, servers: &Servers<'_>) -> Result<Option<SecretString>, PlanError> {
        let has_property = connection.fields().any(|field| field.property == property);
        has_property.ok_or_else(|| PlanError::unconnected(connection.address(), UnconnectedReason::Property(property)))?;
        servers.value(connection.app, &self.get(view, connection)?, property)
    }
}
