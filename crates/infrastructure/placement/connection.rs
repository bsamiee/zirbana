use core::num::NonZero;
use std::borrow::Cow;
use std::collections::BTreeMap;

use secrecy::SecretString;
use url::{Host, Origin};
use zirbana::app::App;
use zirbana::names::Name;
use zirbana::reference::{Address, Segment};
use zirbana::resource::connection::Property;
use zirbana_reachability::paths::{self, Socket, Transport, Trust};

use self::services::ServiceConnection;
use crate::PlanError;
use crate::errors::{IssuedValue, UnconnectedReason};
use crate::services::ServicePlacement;

// --- [MODULES] -------------------------------------------------------------------------

mod bindings;
mod endpoints;
mod services;

// --- [VALUES] --------------------------------------------------------------------------

pub const CONTAINER_AUTHORITIES: &str = "/etc/ssl/authorities/";

// --- [TYPES] ---------------------------------------------------------------------------

#[derive(Debug, Clone, Copy)]
pub enum Credential<'record> {
    Password(&'record SecretString),
    Login { user: &'record str, password: &'record SecretString },
    Key { id: &'record SecretString, secret: &'record SecretString },
}

#[derive(Debug, Clone)]
pub struct Serving<'record> {
    pub endpoint: Option<Endpoint>,
    pub credentials: BTreeMap<&'record str, Credential<'record>>,
}

impl Serving<'_> {
    pub fn values(&self, server: &Name, (login, object): (&str, &str), authorities: &str, properties: impl IntoIterator<Item = Property>) -> Result<BTreeMap<Property, SecretString>, PlanError> {
        let connection = ServiceConnection {
            server: Segment::Instance(server.clone()).into(),
            serving: Some(self),
            login,
            object,
            message: None,
            app: None,
            authority: authority(authorities, server),
            is_named_by_supplier: true,
        };
        properties.into_iter().filter_map(|property| connection.value(property).transpose().map(|value| Ok((property, value?)))).collect()
    }

    #[must_use]
    pub fn certificate(&self, server: &Name, authorities: &str) -> Option<(String, String)> { Some((authority(authorities, server), self.endpoint.as_ref()?.authority()?.to_owned())) }
}

#[derive(Debug, Clone)]
pub struct Servers<'record> {
    pub services: BTreeMap<Name, Serving<'record>>,
    pub workloads: BTreeMap<Address, paths::Endpoint>,
    pub bundle: Option<String> = None,
    pub authorities: Cow<'record, str> = Cow::Borrowed(CONTAINER_AUTHORITIES),
}

impl Servers<'_> {
    #[must_use]
    pub fn certificates(&self) -> BTreeMap<String, String> {
        let services = self.services.iter().filter_map(|(server, serving)| Some((self.file(server), serving.endpoint.as_ref()?.authority()?.to_owned())));
        let workloads = self.workloads.values().filter_map(|endpoint| Some((shared_authority(&self.authorities), certificate(&endpoint.transport)?.to_owned())));
        services.chain(workloads).collect()
    }

    pub fn value<P: ServicePlacement>(&self, app: &App, binding: &Binding<'_, P>, property: Property) -> Result<Option<SecretString>, PlanError> {
        match binding {
            Binding::Process(process) => Ok(self.workload(&(*process).into(), property)?.map(SecretString::from)),
            Binding::Service(ServiceBinding { instance, share, message, login, .. }) => {
                let connection = ServiceConnection {
                    server: instance.address(),
                    serving: self.services.get(&instance.name),
                    login,
                    object: share.object(),
                    message: message.map(|message| message.native_name.as_str()),
                    app: Some(app.id.name()),
                    authority: self.file(&instance.name),
                    is_named_by_supplier: instance.hosting.provider().is_some(),
                };
                connection.value(property)
            }
            Binding::Endpoint(_) | Binding::Granted(_) => Ok(None),
        }
    }

    pub fn workload(&self, workload: &Address, property: Property) -> Result<Option<String>, PlanError> {
        let endpoint = self.workloads.get(workload).and_then(|endpoint| Some((endpoint.socket.as_ref()?, &endpoint.transport)));
        let (Socket { host, port }, transport) = endpoint.ok_or_else(|| PlanError::unissued(workload.clone(), IssuedValue::Address))?;
        match property {
            Property::Host => Ok(Some(unbracketed(host))),
            Property::Port => Ok(Some(port.to_string())),
            Property::Url | Property::PublicUrl => Ok(Some(format!("{}/", origin(transport, host, *port)))),
            Property::Tls => Ok(Some((*transport != Transport::Plain).to_string())),
            Property::Authority => Ok(certificate(transport).map(|_| shared_authority(&self.authorities))),
            _ => Err(PlanError::unconnected(workload.clone().into(), UnconnectedReason::Property(property))),
        }
    }

    fn file(&self, server: &Name) -> String {
        let certificate = self.services.get(server).and_then(|serving| serving.endpoint.as_ref()?.authority());
        let is_shared = certificate.is_some() && certificate == self.bundle.as_deref();
        if is_shared { shared_authority(&self.authorities) } else { authority(&self.authorities, server) }
    }
}

// --- [OPERATIONS] ----------------------------------------------------------------------

#[must_use]
pub fn unbracketed(host: &Host<String>) -> String { host.to_string().trim_matches(['[', ']']).to_owned() }

#[must_use]
pub fn authority(folder: &str, server: &Name) -> String { format!("{folder}{server}.pem") }

#[must_use]
pub fn shared_authority(folder: &str) -> String { format!("{folder}environment.crt") }

fn certificate(transport: &Transport) -> Option<&str> {
    match transport {
        Transport::Tls(Trust::Authority(certificate) | Trust::Server(certificate)) => Some(certificate),
        Transport::Tls(Trust::Public | Trust::Unverified) | Transport::Plain => None,
    }
}

fn origin(transport: &Transport, host: &Host<String>, port: NonZero<u16>) -> String {
    let scheme = match transport {
        Transport::Plain => "http",
        Transport::Tls(_) => "https",
    };
    Origin::Tuple(scheme.to_owned(), host.clone(), port.get()).ascii_serialization()
}

// --- [EXPORTS] -------------------------------------------------------------------------

pub use bindings::{Binding, Bindings, ServiceBinding};
pub use endpoints::{DatabaseEndpoint, Endpoint};
