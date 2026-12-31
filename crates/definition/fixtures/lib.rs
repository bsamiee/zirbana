use core::ops::Deref;
use std::collections::BTreeMap;

use crate::engine::Lease;
use crate::protocol::Isolation;

// --- [MODULES] -------------------------------------------------------------------------

mod container;
#[expect(clippy::disallowed_types, reason = "a mutex without poisoning needs nightly Rust, and this crate builds on stable")]
mod engine;
mod errors;
mod protocol;
mod selection;

// --- [TYPES] ---------------------------------------------------------------------------

#[derive(Debug)]
#[must_use = "the lease ends when the fixture is dropped"]
pub struct Fixture<C> {
    contents: C,
    lease: Lease,
}

impl<C> Deref for Fixture<C> {
    type Target = C;

    fn deref(&self) -> &C { &self.contents }
}

impl<C> Fixture<C> {
    pub fn variables(&self) -> &BTreeMap<String, String> { &self.lease.values.variables }

    pub async fn release(self) -> Result<(), FixtureError> { self.lease.release().await }
}

impl Engine {
    pub async fn fixture<S: Selection>(&self, selection: S) -> Result<Fixture<S::Connections>, FixtureError> {
        let Fixture { contents, lease } = self.lease(selection, Isolation::Shared).await?;
        Ok(Fixture { contents: S::connections(contents), lease })
    }

    pub async fn own_fixture<S: Selection>(&self, selection: S) -> Result<Fixture<S::Containers>, FixtureError> { self.lease(selection, Isolation::Own).await }

    async fn lease<S: Selection>(&self, selection: S, instance: Isolation) -> Result<Fixture<S::Containers>, FixtureError> {
        let lease = self.acquire(selection.subject(), instance).await?;
        Ok(Fixture { contents: selection.containers(&lease)?, lease })
    }
}

// --- [OPERATIONS] ----------------------------------------------------------------------

pub async fn fixture<S: Selection>(selection: S) -> Result<Fixture<S::Connections>, FixtureError> { Engine::default().fixture(selection).await }

pub async fn own_fixture<S: Selection>(selection: S) -> Result<Fixture<S::Containers>, FixtureError> { Engine::default().own_fixture(selection).await }

// --- [EXPORTS] -------------------------------------------------------------------------

pub use container::Container;
pub use engine::Engine;
pub use errors::{FailureClass, FixtureError};
pub use selection::{OwnApp, RunningApp, Selection};
