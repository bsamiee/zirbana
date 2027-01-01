use core::ops::Deref;

use zirbana_resources::{App, AppProcess, Request, Resource, Value};

use crate::engine::Lease;
use crate::protocol::{Part, Subject};
use crate::{Container, FixtureError};

// --- [TYPES] ---------------------------------------------------------------------------

#[diagnostic::on_unimplemented(message = "`{Self}` cannot be leased", note = "lease `APP` of the generated `resources`, a resource that has a `Request`, or up to eight of these in a tuple")]
pub trait Selection: Send + 'static {
    type Connections;
    type Containers;

    fn subject(&self) -> Subject;
    fn containers(self, lease: &Lease) -> Result<Self::Containers, FixtureError>;
    fn connections(containers: Self::Containers) -> Self::Connections;
}

#[derive(Debug)]
pub struct RunningApp(Lease);

impl RunningApp {
    pub fn resource<T: Value>(&self, resource: Resource<T, Request>) -> Result<T, FixtureError> { self.0.resource(&resource).map(|container| container.connection) }
    pub fn process<T: Value>(&self, AppProcess { app, name, .. }: AppProcess<T>) -> Result<Container<T>, FixtureError> { self.0.container(Part::Process(name), &Resource::new(app, name)) }
}

#[derive(Debug)]
pub struct OwnApp(RunningApp);

impl OwnApp {
    pub fn container<T: Value>(&self, resource: Resource<T, Request>) -> Result<Container<T>, FixtureError> { self.0.0.resource(&resource) }
}

impl Deref for OwnApp {
    type Target = RunningApp;

    fn deref(&self) -> &RunningApp { &self.0 }
}

// --- [OPERATIONS] ----------------------------------------------------------------------

impl Selection for App {
    type Connections = RunningApp;
    type Containers = OwnApp;

    fn subject(&self) -> Subject { Subject::App(self.name) }
    fn containers(self, lease: &Lease) -> Result<OwnApp, FixtureError> { Ok(OwnApp(RunningApp(lease.clone()))) }
    fn connections(OwnApp(app): OwnApp) -> RunningApp { app }
}

impl<T: Value + 'static> Selection for Resource<T, Request> {
    type Connections = T;
    type Containers = Container<T>;

    fn subject(&self) -> Subject { Subject::Resources(vec![self.request]) }
    fn containers(self, lease: &Lease) -> Result<Container<T>, FixtureError> { lease.resource(&self) }
    fn connections(container: Container<T>) -> T { container.connection }
}

macro_rules! tuples {
    () => {};
    ($first:ident $resource:ident $(, $next:ident $resources:ident)*) => {
        impl<$first: Value + 'static $(, $next: Value + 'static)*> Selection for (Resource<$first, Request>, $(Resource<$next, Request>,)*) {
            type Connections = ($first, $($next,)*);
            type Containers = (Container<$first>, $(Container<$next>,)*);

            fn subject(&self) -> Subject {
                let ($resource, $($resources,)*) = self;
                Subject::Resources(vec![$resource.request $(, $resources.request)*])
            }

            fn containers(self, lease: &Lease) -> Result<Self::Containers, FixtureError> {
                let ($resource, $($resources,)*) = self;
                Ok((lease.resource(&$resource)?, $(lease.resource(&$resources)?,)*))
            }

            fn connections(($resource, $($resources,)*): Self::Containers) -> Self::Connections { ($resource.connection, $($resources.connection,)*) }
        }

        tuples!($($next $resources),*);
    };
}

tuples!(First first, Second second, Third third, Fourth fourth, Fifth fifth, Sixth sixth, Seventh seventh, Eighth eighth);
