use core::marker::PhantomData;
use core::ops::Deref;
use std::collections::BTreeMap;

use zirbana_resources::{App, AppProcess, Request, Resource, Value};

use crate::engine::Handle;
use crate::protocol::{Entry, Properties, Subject};
use crate::{Container, FixtureError, Instance, Part, Shared};

// --- [TYPES] ---------------------------------------------------------------------------

// --- [CONNECTIONS]

#[derive(Debug)]
#[expect(unnameable_types, reason = "closes `Selection`, as restricting a trait needs nightly Rust")]
pub struct Connections {
    pub(crate) handle: Handle,
    pub(crate) resources: BTreeMap<String, Properties>,
    pub(crate) processes: BTreeMap<String, Properties>,
}

impl Connections {
    fn resource<T: Value>(&self, resource: &Resource<T, Request>) -> Result<Container<T>, FixtureError> { self.container(Part::Resource(resource.request.key), resource) }

    fn container<T: Value, R>(&self, part: Part, reader: &Resource<T, R>) -> Result<Container<T>, FixtureError> {
        let properties = match part {
            Part::Resource(key) => self.resources.get(key),
            Part::Process(name) => self.processes.get(name),
        };
        let properties = properties.ok_or(FixtureError::Absent { app: reader.app, part })?;
        let connection = reader.read_from(|name| properties.get(name.strip_prefix(reader.variable)?.strip_prefix('_')?))?;
        Ok(Container { connection, part, handle: self.handle.clone() })
    }
}

// --- [APPS]

#[derive(Debug)]
pub struct RunningApp<I = Shared> {
    app: App,
    connections: Connections,
    instance: PhantomData<I>,
}

impl<I: Instance> RunningApp<I> {
    pub fn resource<T: Value>(&self, resource: Resource<T, Request>) -> Result<impl Deref<Target = I::Connection<T>>, FixtureError> {
        self.container(Part::Resource(resource.request.key), &resource).map(I::lend).map(Box::new)
    }

    pub fn process<T: Value>(&self, AppProcess { app, name, .. }: AppProcess<T>) -> Result<impl Deref<Target = Container<T>>, FixtureError> {
        self.container(Part::Process(name), &Resource::new(app, name)).map(Box::new)
    }

    fn container<T: Value, R>(&self, part: Part, reader: &Resource<T, R>) -> Result<Container<T>, FixtureError> {
        (self.app.name == reader.app).ok_or(FixtureError::Absent { app: reader.app, part })?;
        self.connections.container(part, reader)
    }
}

// --- [SELECTIONS]

#[diagnostic::on_unimplemented(message = "`{Self}` cannot be leased", note = "lease `APP` of the generated `resources`, a resource that has a `Request`, or up to eight of these in a tuple")]
pub trait Selection: Send + 'static {
    type Contents<I: Instance>;

    fn subject(&self) -> Result<Subject, FixtureError>;

    fn contents<I: Instance>(self, connections: Connections) -> Result<Self::Contents<I>, FixtureError>;
}

impl Selection for App {
    type Contents<I: Instance> = RunningApp<I>;

    fn subject(&self) -> Result<Subject, FixtureError> { Ok(Subject::App(self.name)) }

    fn contents<I: Instance>(self, connections: Connections) -> Result<RunningApp<I>, FixtureError> { Ok(RunningApp { app: self, connections, instance: PhantomData }) }
}

impl<T: Value + 'static> Selection for Resource<T, Request> {
    type Contents<I: Instance> = I::Connection<T>;

    fn subject(&self) -> Result<Subject, FixtureError> { Ok(Subject::Resources(vec![entry(self.request)?])) }

    fn contents<I: Instance>(self, connections: Connections) -> Result<I::Connection<T>, FixtureError> { connections.resource(&self).map(I::lend) }
}

macro_rules! tuples {
    () => {};
    ($first:ident $resource:ident $(, $next:ident $resources:ident)*) => {
        impl<$first: Value + 'static $(, $next: Value + 'static)*> Selection for (Resource<$first, Request>, $(Resource<$next, Request>,)*) {
            type Contents<I: Instance> = (I::Connection<$first>, $(I::Connection<$next>,)*);

            fn subject(&self) -> Result<Subject, FixtureError> {
                let ($resource, $($resources,)*) = self;
                Ok(Subject::Resources(vec![entry($resource.request)? $(, entry($resources.request)?)*]))
            }

            fn contents<I: Instance>(self, connections: Connections) -> Result<Self::Contents<I>, FixtureError> {
                let ($resource, $($resources,)*) = self;
                Ok((I::lend(connections.resource(&$resource)?), $(I::lend(connections.resource(&$resources)?),)*))
            }
        }

        tuples!($($next $resources),*);
    };
}

tuples!(First first, Second second, Third third, Fourth fourth, Fifth fifth, Sixth sixth, Seventh seventh, Eighth eighth);

// --- [OPERATIONS] ----------------------------------------------------------------------

fn entry(Request { key, declaration, local }: Request) -> Result<Entry, FixtureError> {
    let read = |text: &str| text.parse::<serde_json::Value>().map_err(|source| FixtureError::Request { key, source });
    Ok(Entry { key, request: read(declaration)?, local: local.map(read).transpose()? })
}
