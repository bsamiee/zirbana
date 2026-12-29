use core::num::NonZero;
use std::collections::BTreeMap;

use nonempty_collections::NEVec;
use secrecy::SecretString;
use url::{Host, Origin};
use validated::Validated;
use zirbana::hosting::ServiceKind;
use zirbana::names::{Key, Name, VariableName};
use zirbana::reference::Address;
use zirbana::resource::connection::{Connection, Property};
use zirbana::values::View;
use zirbana::{app::App, errors::Subject};

use self::services::{ServiceConnection, Tenant, workload_field};
use crate::{PlanError, services::ServicePlacement};

// --- [MODULES] -------------------------------------------------------------------------

mod bindings;
mod endpoints;
mod services;

// --- [TYPES] ---------------------------------------------------------------------------

#[derive(Debug, Clone, Copy)]
pub enum Credential<'kept> {
    Password(&'kept SecretString),
    Login { user: &'kept str, password: &'kept SecretString },
    Key { id: &'kept SecretString, secret: &'kept SecretString },
}

// --- [OPERATIONS] ----------------------------------------------------------------------

impl<'app, P: ServicePlacement> Bindings<'app, P> {
    pub fn connect(
        &self,
        view: View<'app>,
        app: &'app App,
        kept: &BTreeMap<Name, Serving<'_>>,
        access: Access<'_>,
        peers: &BTreeMap<Address, (Host<String>, NonZero<u16>)>,
    ) -> Result<Vec<(VariableName, SecretString)>, NEVec<PlanError>> {
        self.connect_fields(view, app, kept, access, peers, app.connections())
    }

    pub fn field(
        &self,
        view: View<'app>,
        app: &'app App,
        (key, property): (&Key, Property),
        kept: &BTreeMap<Name, Serving<'_>>,
        access: Access<'_>,
        peers: &BTreeMap<Address, (Host<String>, NonZero<u16>)>,
    ) -> Result<Option<SecretString>, NEVec<PlanError>> {
        let absent = || PlanError::unconnected(Subject::from(app.address(key).unwrap_or_else(|| (&app.id).into())), format!("has no {property} field of resource `{key}`"));
        let connection = app.connection(key).ok_or_else(|| NEVec::new(absent()))?;
        let fields = connection.fields.into_iter().filter(|field| field.property == property).collect::<Vec<_>>();
        (!fields.is_empty()).ok_or_else(|| NEVec::new(absent()))?;
        let selected = self.connect_fields(view, app, kept, access, peers, [(key, Connection { fields, ..connection })])?;
        Ok(selected.into_iter().next().map(|(_, value)| value))
    }

    fn connect_fields<'key>(
        &self,
        view: View<'app>,
        app: &'app App,
        kept: &BTreeMap<Name, Serving<'_>>,
        access: Access<'_>,
        peers: &BTreeMap<Address, (Host<String>, NonZero<u16>)>,
        requests: impl IntoIterator<Item = (&'key Key, Connection<'app>)>,
    ) -> Result<Vec<(VariableName, SecretString)>, NEVec<PlanError>> {
        let connections = requests.into_iter().filter(|(_, need)| !need.fields.is_empty()).map(|(key, Connection { kind, fields, request, .. })| -> Result<Vec<_>, PlanError> {
            match self.bind(view, app, (key, request))? {
                Binding::Process(reference) => {
                    let endpoint = access.peer(view, &reference.into(), peers)?;
                    fields.into_iter().map(|field| workload_field(&reference.into(), &endpoint, field.property).map(|text| (field.variable, SecretString::from(text)))).collect()
                }
                Binding::Endpoint(_) | Binding::Granted(_) => Ok(Vec::new()),
                Binding::Service(bound) => {
                    let tenant = Tenant { login: bound.credential_name(), object: bound.share.object(), message: bound.message.map(|message| message.native_name.as_str()), app: Some(app.id.name()) };
                    let connection = ServiceConnection::new(kind, bound.instance, kept.get(bound.instance.name()), access, tenant)?;
                    fields.into_iter().filter_map(|field| connection.field(field.property).transpose().map(|value| Ok((field.variable, value?)))).collect()
                }
            }
        });
        connections.collect::<Validated<Vec<_>, _>>().map(|values| values.into_iter().flatten().collect()).ok()
    }
}

impl Access<'_> {
    pub fn workload(self, view: View<'_>, workload: &Address, property: Property, peers: &BTreeMap<Address, (Host<String>, NonZero<u16>)>) -> Result<String, PlanError> {
        workload_field(workload, &self.peer(view, workload, peers)?, property)
    }
}

pub fn outputs(
    category: ServiceKind,
    instance: &Name,
    endpoint: &Endpoint,
    (login, object): (&str, &str),
    credentials: &BTreeMap<&str, Credential<'_>>,
    access: Access<'_>,
    fields: impl IntoIterator<Item = Property>,
) -> Result<Vec<(Property, SecretString)>, PlanError> {
    let connection = ServiceConnection::at(category, instance, endpoint, credentials, Tenant { login, object, message: None, app: None }, access)?;
    fields.into_iter().filter_map(|property| connection.field(property).transpose().map(|value| Ok((property, value?)))).collect()
}

#[must_use]
pub fn unbracketed(host: &Host<String>) -> String { host.to_string().trim_matches(['[', ']']).to_owned() }

fn origin(scheme: &str, host: &Host<String>, port: NonZero<u16>) -> String { Origin::Tuple(scheme.to_owned(), host.clone(), port.get()).ascii_serialization() }

// --- [EXPORTS] -------------------------------------------------------------------------

pub(crate) use bindings::source;
pub use bindings::{Binding, Bindings, ServiceBinding};
pub use endpoints::{Access, BucketEndpoint, Checksums, DatabaseEndpoint, Endpoint, ServiceEndpoint, Serving};
