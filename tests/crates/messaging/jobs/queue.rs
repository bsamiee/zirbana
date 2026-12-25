use proptest::prelude::ProptestConfig;
use proptest::property_test;
use tokio::runtime::Builder;
use zirbana_jobs::{MemoryQueue, PositiveDuration};
use zirbana_jobs_tests::{Command, commands, follows};

// --- [TESTS] ---------------------------------------------------------------------------

#[property_test(config = ProptestConfig { max_shrink_iters: 1_024, ..ProptestConfig::with_cases(1_024) })]
fn a_queue_in_memory_follows_the_model(#[strategy = commands()] commands: Vec<Command>) {
    let runtime = Builder::new_current_thread().enable_time().start_paused(true).build()?;
    runtime.block_on(follows(&MemoryQueue::new(PositiveDuration::MAX), &commands))?;
}
