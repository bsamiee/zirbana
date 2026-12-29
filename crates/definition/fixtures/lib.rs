use core::fmt;
use core::marker::PhantomData;
use core::ops::Deref;
use core::pin::Pin;
use std::collections::BTreeMap;

use serde_json::json;
use zirbana_resources::{Resource, Value};

use crate::engine::{Acquired, Lease};

// --- [MODULES] -------------------------------------------------------------------------

mod engine;
mod errors;
mod selection;

// --- [TYPES] ---------------------------------------------------------------------------

// --- [INSTANCES]

pub trait Instance: Send + 'static {
    const NAME: &'static str;
}

#[derive(Debug)]
pub struct Shared;

impl Instance for Shared {
    const NAME: &'static str = "shared";
}

#[derive(Debug)]
pub struct Own;

impl Instance for Own {
    const NAME: &'static str = "own";
}

// --- [REQUESTS]

#[derive(Debug, Clone)]
#[must_use = "awaiting the request leases the fixture"]
pub struct FixtureRequest<R, I = Shared> {
    engine: Engine,
    selection: R,
    instance: PhantomData<I>,
}

impl Engine {
    pub fn fixture<R: Leasable>(&self, selection: R) -> FixtureRequest<R> { FixtureRequest { engine: self.clone(), selection, instance: PhantomData } }
}

impl<R: Leasable> FixtureRequest<R> {
    pub fn own(self) -> FixtureRequest<R, Own> {
        let Self { engine, selection, .. } = self;
        FixtureRequest { engine, selection, instance: PhantomData }
    }
}

impl<R: Leasable + Send + 'static, I: Instance> IntoFuture for FixtureRequest<R, I> {
    type Output = Result<Fixture<R, I>, FixtureError>;
    type IntoFuture = Pin<Box<dyn Future<Output = Self::Output> + Send>>;

    fn into_future(self) -> Self::IntoFuture {
        let Self { engine, selection, .. } = self;
        Box::pin(async move {
            let Acquired { lease, values, variables } = engine.acquire(selection.acquisition(I::NAME)?).await?;
            Ok(Fixture { connections: selection.connections(values)?, variables, selection, lease, instance: PhantomData })
        })
    }
}

// --- [FIXTURES]

#[must_use = "the lease ends when the fixture is dropped"]
pub struct Fixture<R: Leasable, I = Shared> {
    connections: R::Connections,
    variables: BTreeMap<String, String>,
    selection: R,
    lease: Lease,
    instance: PhantomData<I>,
}

impl<R: Leasable, I> Deref for Fixture<R, I> {
    type Target = R::Connections;

    fn deref(&self) -> &R::Connections { &self.connections }
}

impl<R: Leasable<Connections: fmt::Debug>, I> fmt::Debug for Fixture<R, I> {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result { formatter.debug_tuple("Fixture").field(&self.connections).finish() }
}

impl<R: Leasable, I> Fixture<R, I> {
    #[must_use]
    pub const fn variables(&self) -> &BTreeMap<String, String> { &self.variables }

    pub async fn release(self) -> Result<(), FixtureError> { self.lease.release().await }

    async fn perform<P: Part<R, I>>(&self, operation: &str, part: &P) -> Result<(), FixtureError> { self.lease.perform(json!({ (P::KIND): part.name()?, "operation": operation })).await }
}

impl<T: Value> Fixture<Resource<T>, Own> {
    pub async fn stop(&self) -> Result<(), FixtureError> { self.perform("stop", &self.selection).await }

    pub async fn crash(&self) -> Result<(), FixtureError> { self.perform("crash", &self.selection).await }

    pub async fn start(&self) -> Result<(), FixtureError> { self.perform("start", &self.selection).await }
}

impl<R: Group, I> Fixture<R, I> {
    pub async fn stop(&self, part: impl Part<R, I>) -> Result<(), FixtureError> { self.perform("stop", &part).await }

    pub async fn crash(&self, part: impl Part<R, I>) -> Result<(), FixtureError> { self.perform("crash", &part).await }

    pub async fn start(&self, part: impl Part<R, I>) -> Result<(), FixtureError> { self.perform("start", &part).await }
}

// --- [OPERATIONS] ----------------------------------------------------------------------

pub fn fixture<R: Leasable>(selection: R) -> FixtureRequest<R> { Engine::default().fixture(selection) }

// --- [EXPORTS] -------------------------------------------------------------------------

pub use engine::Engine;
pub use errors::FixtureError;
pub use selection::{FixtureValues, Group, Leasable, Part};
