use core::error::Error;
use std::io;

use proptest::test_runner::TestCaseError;
use tokio::runtime::Builder;

// --- [OPERATIONS] ----------------------------------------------------------------------

pub fn block_on<T>(work: impl Future<Output = Result<T, Box<dyn Error + Send + Sync>>>) -> Result<T, TestCaseError> {
    Builder::new_current_thread().enable_all().build().map_err(Into::into).and_then(|runtime| runtime.block_on(work)).map_err(|error| TestCaseError::fail(error.to_string()))
}

pub fn block_on_paused<T>(work: impl Future<Output = T>) -> io::Result<T> { Builder::new_current_thread().enable_time().start_paused(true).build().map(|runtime| runtime.block_on(work)) }
