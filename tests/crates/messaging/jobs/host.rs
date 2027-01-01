use zirbana_jobs::postgres::schema::{QueueDefinition, StreamStorage};
use zirbana_jobs::{ErrorCode, JobsError};
use zirbana_jobs_tests::postgres::stream;

// --- [MODULES] -------------------------------------------------------------------------

mod bindings;
mod copies;
mod delivery;
mod moves;
mod queues;
mod relay;
mod store;
mod streams;
mod typescript;

// --- [VALUES] --------------------------------------------------------------------------

const ORDERS: &str = "orders";
const EVENTS: &str = "events";
const MAIL: &str = "mail";

// --- [OPERATIONS] ----------------------------------------------------------------------

fn code<T>(answer: Result<T, JobsError>) -> Option<ErrorCode> { answer.err().and_then(|refusal| refusal.code()) }
fn events() -> QueueDefinition { stream(EVENTS, StreamStorage::default()) }
