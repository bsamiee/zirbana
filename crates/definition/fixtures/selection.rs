use core::fmt;
use std::collections::BTreeMap;

use serde::{Deserialize, Serialize};
use serde_json::json;
use serde_json::value::RawValue;
use zirbana_resources::{App, AppProcess, Request, Resource, Value};

use crate::engine::read;
use crate::{FixtureError, Instance, Own};

// --- [TYPES] ---------------------------------------------------------------------------

// --- [VALUES]

#[derive(Deserialize)]
pub struct FixtureValues {
    resources: BTreeMap<String, BTreeMap<String, String>>,
    #[serde(default)]
    processes: BTreeMap<String, BTreeMap<String, String>>,
}

impl FixtureValues {
    pub fn resource<T: Value>(&self, resource: Resource<T>) -> Result<T, FixtureError> {
        let key = declared(resource)?.key;
        connection(self.resources.get(key).ok_or(FixtureError::Absent { part: "resource", key })?, resource)
    }

    pub fn process<T: Value>(&self, process: AppProcess<T>) -> Result<T, FixtureError> {
        let key = process.name();
        connection(self.processes.get(key).ok_or(FixtureError::Absent { part: "process", key })?, Resource::new(process.app(), key))
    }
}

impl fmt::Debug for FixtureValues {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        formatter.debug_struct("FixtureValues").field("resources", &self.resources.keys()).field("processes", &self.processes.keys()).finish()
    }
}

// --- [ENTRIES]

#[derive(Serialize)]
struct Entry {
    key: &'static str,
    request: &'static RawValue,
    #[serde(skip_serializing_if = "Option::is_none")]
    local: Option<&'static RawValue>,
}

impl Entry {
    fn new<T>(resource: Resource<T>) -> Result<Self, FixtureError> {
        let Request { key, declaration, local } = declared(resource)?;
        Ok(Self { key, request: read(declaration)?, local: local.map(read).transpose()? })
    }
}

// --- [SELECTIONS]

pub trait Leasable {
    type Connections;

    fn acquisition(&self, instance: &str) -> Result<serde_json::Value, FixtureError>;

    fn connections(&self, values: FixtureValues) -> Result<Self::Connections, FixtureError>;
}

pub trait Group: Leasable {}

impl<T: Value> Leasable for Resource<T> {
    type Connections = T;

    fn acquisition(&self, instance: &str) -> Result<serde_json::Value, FixtureError> { Ok(json!({ "resources": [Entry::new(*self)?], "instance": instance })) }

    fn connections(&self, values: FixtureValues) -> Result<T, FixtureError> { values.resource(*self) }
}

macro_rules! groups {
    ($(($($connection:ident $resource:ident),+)),+ $(,)?) => {$(
        impl<$($connection: Value),+> Leasable for ($(Resource<$connection>,)+) {
            type Connections = ($($connection,)+);

            fn acquisition(&self, instance: &str) -> Result<serde_json::Value, FixtureError> {
                let ($($resource,)+) = *self;
                Ok(json!({ "resources": [$(Entry::new($resource)?),+], "instance": instance }))
            }

            fn connections(&self, values: FixtureValues) -> Result<Self::Connections, FixtureError> {
                let ($($resource,)+) = *self;
                Ok(($(values.resource($resource)?,)+))
            }
        }

        impl<$($connection: Value),+> Group for ($(Resource<$connection>,)+) {}
    )+};
}

groups! {
    (First first, Second second),
    (First first, Second second, Third third),
    (First first, Second second, Third third, Fourth fourth),
    (First first, Second second, Third third, Fourth fourth, Fifth fifth),
    (First first, Second second, Third third, Fourth fourth, Fifth fifth, Sixth sixth),
    (First first, Second second, Third third, Fourth fourth, Fifth fifth, Sixth sixth, Seventh seventh),
    (First first, Second second, Third third, Fourth fourth, Fifth fifth, Sixth sixth, Seventh seventh, Eighth eighth),
}

impl Leasable for App {
    type Connections = FixtureValues;

    fn acquisition(&self, instance: &str) -> Result<serde_json::Value, FixtureError> { Ok(json!({ "app": self.name, "instance": instance })) }

    fn connections(&self, values: FixtureValues) -> Result<FixtureValues, FixtureError> { Ok(values) }
}

impl Group for App {}

// --- [PARTS]

#[diagnostic::on_unimplemented(
    message = "this fixture cannot stop, crash or start `{Self}`",
    note = "servers of a shared fixture serve other tests too, so lease the resource with `own()`",
    note = "processes run in a fixture of `resources::APP` alone"
)]
pub trait Part<R, I> {
    const KIND: &'static str;

    fn name(&self) -> Result<&'static str, FixtureError>;
}

impl<T, R> Part<R, Own> for Resource<T> {
    const KIND: &'static str = "resource";

    fn name(&self) -> Result<&'static str, FixtureError> { declared(*self).map(|request| request.key) }
}

impl<T, I: Instance> Part<App, I> for AppProcess<T> {
    const KIND: &'static str = "process";

    fn name(&self) -> Result<&'static str, FixtureError> { Ok((*self).name()) }
}

// --- [OPERATIONS] ----------------------------------------------------------------------

fn declared<T>(resource: Resource<T>) -> Result<Request, FixtureError> { resource.request().ok_or(FixtureError::Undeclared { variable: resource.variable() }) }

fn connection<T: Value>(properties: &BTreeMap<String, String>, reader: Resource<T>) -> Result<T, FixtureError> {
    Ok(reader.read_from(|name| properties.get(name.strip_prefix(reader.variable())?.strip_prefix('_')?))?)
}
