use core::marker::PhantomData;

use zirbana_resources::{App, AppProcess, Request, Resource, Value};

use crate::engine::Lease;
use crate::protocol::{Part, Subject};
use crate::{Container, FixtureError};

// --- [TYPES] ---------------------------------------------------------------------------

// --- [SERVERS]

pub trait Isolation: Send + 'static {
    const INSTANCE: &'static str;

    type Connection<T>;

    fn connection<T: Value>(lease: &Lease, resource: &Resource<T, Request>) -> Result<Self::Connection<T>, FixtureError>;
}

#[derive(Debug)]
pub struct Shared;

impl Isolation for Shared {
    const INSTANCE: &'static str = "shared";

    type Connection<T> = T;

    fn connection<T: Value>(lease: &Lease, resource: &Resource<T, Request>) -> Result<T, FixtureError> { Own::connection(lease, resource).map(|container| container.connection) }
}

#[derive(Debug)]
pub struct Own;

impl Isolation for Own {
    const INSTANCE: &'static str = "own";

    type Connection<T> = Container<T>;

    fn connection<T: Value>(lease: &Lease, resource: &Resource<T, Request>) -> Result<Container<T>, FixtureError> { lease.container(Part::Resource(resource.request.key), resource) }
}

// --- [CONTENTS]

#[diagnostic::on_unimplemented(message = "`{Self}` cannot be leased", note = "lease `APP` of the generated `resources`, a resource that has a `Request`, or up to eight of these in a tuple")]
pub trait Selection: Send + 'static {
    type Contents<I: Isolation>;

    fn subject(&self) -> Subject;
    fn contents<I: Isolation>(self, lease: &Lease) -> Result<Self::Contents<I>, FixtureError>;
}

#[derive(Debug)]
pub struct RunningApp<I = Shared> {
    lease: Lease,
    isolation: PhantomData<I>,
}

impl<I: Isolation> RunningApp<I> {
    pub fn resource<T: Value>(&self, resource: Resource<T, Request>) -> Result<I::Connection<T>, FixtureError> { I::connection(&self.lease, &resource) }
    pub fn process<T: Value>(&self, AppProcess { app, name, .. }: AppProcess<T>) -> Result<Container<T>, FixtureError> { self.lease.container(Part::Process(name), &Resource::new(app, name)) }
}

// --- [OPERATIONS] ----------------------------------------------------------------------

impl Selection for App {
    type Contents<I: Isolation> = RunningApp<I>;

    fn subject(&self) -> Subject { Subject::App(self.name) }
    fn contents<I: Isolation>(self, lease: &Lease) -> Result<RunningApp<I>, FixtureError> { Ok(RunningApp { lease: lease.clone(), isolation: PhantomData }) }
}

impl<T: Value + 'static> Selection for Resource<T, Request> {
    type Contents<I: Isolation> = I::Connection<T>;

    fn subject(&self) -> Subject { Subject::Resources(vec![self.request]) }
    fn contents<I: Isolation>(self, lease: &Lease) -> Result<I::Connection<T>, FixtureError> { I::connection(lease, &self) }
}

macro_rules! tuples {
    () => {};
    ($first:ident $resource:ident $(, $next:ident $resources:ident)*) => {
        impl<$first: Value + 'static $(, $next: Value + 'static)*> Selection for (Resource<$first, Request>, $(Resource<$next, Request>,)*) {
            type Contents<I: Isolation> = (I::Connection<$first>, $(I::Connection<$next>,)*);

            fn subject(&self) -> Subject {
                let ($resource, $($resources,)*) = self;
                Subject::Resources(vec![$resource.request $(, $resources.request)*])
            }

            fn contents<I: Isolation>(self, lease: &Lease) -> Result<Self::Contents<I>, FixtureError> {
                let ($resource, $($resources,)*) = self;
                Ok((I::connection(lease, &$resource)?, $(I::connection(lease, &$resources)?,)*))
            }
        }

        tuples!($($next $resources),*);
    };
}

tuples!(First first, Second second, Third third, Fourth fourth, Fifth fifth, Sixth sixth, Seventh seventh, Eighth eighth);
