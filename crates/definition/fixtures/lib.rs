use core::ops::Deref;
use std::collections::BTreeMap;

use crate::engine::Lease;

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

impl<C> Fixture<C> {
    pub fn variables(&self) -> &BTreeMap<String, String> { &self.lease.values.variables }
    pub async fn release(self) -> Result<(), FixtureError> { self.lease.release().await }
}

impl<C> Deref for Fixture<C> {
    type Target = C;

    fn deref(&self) -> &C { &self.contents }
}

// --- [OPERATIONS] ----------------------------------------------------------------------

pub async fn fixture<S: Selection>(selection: S) -> Result<Fixture<S::Contents<Shared>>, FixtureError> { Engine::default().fixture(selection).await }
pub async fn own_fixture<S: Selection>(selection: S) -> Result<Fixture<S::Contents<Own>>, FixtureError> { Engine::default().own_fixture(selection).await }

impl Engine {
    pub async fn fixture<S: Selection>(&self, selection: S) -> Result<Fixture<S::Contents<Shared>>, FixtureError> { self.lease::<S, Shared>(selection).await }
    pub async fn own_fixture<S: Selection>(&self, selection: S) -> Result<Fixture<S::Contents<Own>>, FixtureError> { self.lease::<S, Own>(selection).await }

    async fn lease<S: Selection, I: Isolation>(&self, selection: S) -> Result<Fixture<S::Contents<I>>, FixtureError> {
        let lease = self.acquire(selection.subject(), I::INSTANCE).await?;
        Ok(Fixture { contents: selection.contents::<I>(&lease)?, lease })
    }
}

// --- [EXPORTS] -------------------------------------------------------------------------

pub use container::Container;
pub use engine::Engine;
pub use errors::{FailureClass, FixtureError};
pub use selection::{Isolation, Own, RunningApp, Selection, Shared};
