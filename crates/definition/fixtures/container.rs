use core::ops::Deref;

use crate::FixtureError;
use crate::engine::Lease;
use crate::protocol::{Action, Operation, Part};

// --- [TYPES] ---------------------------------------------------------------------------

#[derive(Debug)]
pub struct Container<T> {
    pub(crate) connection: T,
    pub(crate) part: Part,
    pub(crate) lease: Lease,
}

impl<T> Deref for Container<T> {
    type Target = T;

    fn deref(&self) -> &T { &self.connection }
}

impl<T> Container<T> {
    pub async fn stop(&self) -> Result<(), FixtureError> { self.perform(Operation::Stop).await }

    pub async fn crash(&self) -> Result<(), FixtureError> { self.perform(Operation::Crash).await }

    pub async fn start(&self) -> Result<(), FixtureError> { self.perform(Operation::Start).await }

    async fn perform(&self, operation: Operation) -> Result<(), FixtureError> { self.lease.perform(Action { part: self.part, operation }).await }
}
