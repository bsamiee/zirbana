use core::error::Error;
use std::process::{Stdio, Termination};
use std::{env, io, thread};

use proptest::test_runner::TestCaseError;
use tokio::process::Command;
use tokio::runtime::Builder;

// --- [OPERATIONS] ----------------------------------------------------------------------

pub fn block_on<T>(work: impl Future<Output = Result<T, Box<dyn Error + Send + Sync>>>) -> Result<T, TestCaseError> {
    Builder::new_current_thread().enable_all().build().map_err(Into::into).and_then(|runtime| runtime.block_on(work)).map_err(|error| TestCaseError::fail(error.to_string()))
}

pub fn block_on_paused<T>(work: impl Future<Output = T>) -> io::Result<T> { Builder::new_current_thread().enable_time().start_paused(true).build().map(|runtime| runtime.block_on(work)) }

#[expect(clippy::disallowed_methods, reason = "The test harness reads its arguments itself, and this one is for the case")]
pub async fn child_process(program: impl Future<Output: Termination>) -> io::Result<Command> {
    const CHILD: &str = "in a process of its own";
    if env::args_os().any(|argument| argument == CHILD) {
        program.await.report().exit_process();
    }
    let current = thread::current();
    let case = current.name().ok_or_else(|| io::Error::other("a case is found again by the name of its thread, and this one has none"))?;
    let mut command = Command::new(env::current_exe()?);
    command.args(["--exact", case, CHILD, "--no-capture"]).stdin(Stdio::null()).stdout(Stdio::null()).kill_on_drop(true);
    Ok(command)
}
