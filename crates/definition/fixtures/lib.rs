use core::fmt;
use core::marker::PhantomData;
use core::ops::Deref;
use core::pin::Pin;
use std::collections::BTreeMap;

use crate::engine::Lease;
use crate::protocol::{Isolation, Values};
use crate::selection::Connections;

// --- [MODULES] -------------------------------------------------------------------------

mod container;
#[expect(clippy::disallowed_types, reason = "a mutex without poisoning needs nightly Rust, and this crate builds on stable")]
mod engine;
mod errors;
mod protocol;
mod selection;

// --- [TYPES] ---------------------------------------------------------------------------

// --- [INSTANCES]

pub trait Instance: 'static {
    const ISOLATION: Isolation;

    type Connection<T>;

    fn lend<T>(container: Container<T>) -> Self::Connection<T>;
}

#[derive(Debug, Clone, Copy)]
pub struct Shared;

impl Instance for Shared {
    const ISOLATION: Isolation = Isolation::Shared;

    type Connection<T> = T;

    fn lend<T>(container: Container<T>) -> T { container.connection }
}

#[derive(Debug, Clone, Copy)]
pub struct Own;

impl Instance for Own {
    const ISOLATION: Isolation = Isolation::Own;

    type Connection<T> = Container<T>;

    fn lend<T>(container: Container<T>) -> Container<T> { container }
}

// --- [REQUESTS]

#[derive(Debug, Clone)]
#[must_use = "awaiting the request leases the fixture"]
pub struct FixtureRequest<S, I = Shared> {
    engine: Engine,
    selection: S,
    instance: PhantomData<I>,
}

impl Engine {
    pub fn fixture<S: Selection>(&self, selection: S) -> FixtureRequest<S> { FixtureRequest { engine: self.clone(), selection, instance: PhantomData } }
}

impl<S: Selection> FixtureRequest<S> {
    pub fn own(self) -> FixtureRequest<S, Own> {
        let Self { engine, selection, .. } = self;
        FixtureRequest { engine, selection, instance: PhantomData }
    }
}

impl<S: Selection, I: Instance> IntoFuture for FixtureRequest<S, I> {
    type Output = Result<Fixture<S::Contents<I>>, FixtureError>;
    type IntoFuture = Pin<Box<dyn Future<Output = Self::Output> + Send>>;

    fn into_future(self) -> Self::IntoFuture {
        let Self { engine, selection, .. } = self;
        Box::pin(async move {
            let (lease, Values { resources, processes, variables }) = engine.acquire(selection.subject()?, I::ISOLATION).await?;
            let contents = selection.contents::<I>(Connections { handle: lease.handle().clone(), resources, processes })?;
            Ok(Fixture { contents, variables, lease })
        })
    }
}

// --- [FIXTURES]

#[must_use = "the lease ends when the fixture is dropped"]
pub struct Fixture<C> {
    contents: C,
    variables: BTreeMap<String, String>,
    lease: Lease,
}

impl<C> Deref for Fixture<C> {
    type Target = C;

    fn deref(&self) -> &C { &self.contents }
}

impl<C: fmt::Debug> fmt::Debug for Fixture<C> {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result { formatter.debug_tuple("Fixture").field(&self.contents).finish() }
}

impl<C> Fixture<C> {
    #[must_use]
    pub const fn variables(&self) -> &BTreeMap<String, String> { &self.variables }

    pub async fn release(self) -> Result<(), FixtureError> { self.lease.release().await }
}

// --- [OPERATIONS] ----------------------------------------------------------------------

pub fn fixture<S: Selection>(selection: S) -> FixtureRequest<S> { Engine::default().fixture(selection) }

// --- [EXPORTS] -------------------------------------------------------------------------

pub use container::Container;
pub use engine::Engine;
pub use errors::FixtureError;
pub use protocol::{FailureClass, Part};
pub use selection::{RunningApp, Selection};
