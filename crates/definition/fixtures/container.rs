use core::ops::Deref;

use zirbana_resources::{Request, Resource, Value};

use crate::engine::Lease;
use crate::protocol::{Operation, Part};
use crate::{FailureClass, FixtureError};

// --- [TYPES] ---------------------------------------------------------------------------

#[derive(Debug)]
pub struct Container<T> {
    pub(crate) connection: T,
    part: Part,
    lease: Lease,
}

impl<T> Deref for Container<T> {
    type Target = T;

    fn deref(&self) -> &T { &self.connection }
}

impl<T> Container<T> {
    pub async fn stop(&self) -> Result<(), FixtureError> { self.lease.perform(self.part, Operation::Stop).await }

    pub async fn crash(&self) -> Result<(), FixtureError> { self.lease.perform(self.part, Operation::Crash).await }

    pub async fn start(&self) -> Result<(), FixtureError> { self.lease.perform(self.part, Operation::Start).await }
}

// --- [OPERATIONS] ----------------------------------------------------------------------

impl Lease {
    pub(crate) fn resource<T: Value>(&self, resource: &Resource<T, Request>) -> Result<Container<T>, FixtureError> { self.container(Part::Resource(resource.request.key), resource) }

    pub(crate) fn container<T: Value, R>(&self, part: Part, reader: &Resource<T, R>) -> Result<Container<T>, FixtureError> {
        let app = reader.app;
        let values = match part {
            Part::Resource(key) => self.values.resources.get(key),
            Part::Process(name) => self.values.processes.get(name),
        };
        let values = values.filter(|_| self.app.is_none_or(|leased| leased == app)).ok_or_else(|| {
            let reason = format_args!("this fixture has no {part} of app `{app}`. Lease that app, or run `zirbana generate` if its definition changed");
            FixtureError::new(FailureClass::Refused, reason)
        })?;
        let connection = reader.read_from(|name| values.get(name.strip_prefix(reader.variable)?.strip_prefix('_')?))?;
        Ok(Container { connection, part, lease: self.clone() })
    }
}
