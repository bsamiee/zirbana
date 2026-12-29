use std::sync::Arc;

use secrecy::ExposeSecret;
use zirbana_state::{Environment, Snapshot, StateFailure, StateKey};

// --- [MODULES] -------------------------------------------------------------------------

mod attachments;
mod claims;
mod host;
mod readers;
mod releases;
mod transfers;

// --- [FIXTURES] ------------------------------------------------------------------------

fn entries(state: &Snapshot<String, String>) -> Vec<(&str, &str)> { state.iter().map(|(address, value)| (address.as_str(), value.as_str())).collect() }

fn key() -> Result<Arc<StateKey>, StateFailure> { StateKey::generate().expose_secret().parse().map(Arc::new) }

async fn object_count(environment: &Environment) -> Result<usize, StateFailure> { Ok(environment.store.list(&environment.root).await?.len()) }
