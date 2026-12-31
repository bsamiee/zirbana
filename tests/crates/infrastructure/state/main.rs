#![feature(default_field_values, nonpoison_mutex, sync_nonpoison)]

use std::sync::Arc;

use secrecy::ExposeSecret;
use zirbana_state::{Partition, Snapshot, StateFailure, StateKey};
use zirbana_state_tests::{Memory, over};

// --- [MODULES] -------------------------------------------------------------------------

mod attachments;
mod claims;
mod documents;
mod exchange;
mod host;
mod model;
mod readers;
mod transfers;

// --- [FIXTURES] ------------------------------------------------------------------------

fn entries(state: &Snapshot<String, String>) -> Vec<(&str, &str)> { state.iter().map(|(address, value)| (address.as_str(), value.as_str())).collect() }

fn encrypted(memory: &Memory, key: &Arc<StateKey>) -> Partition { Partition { key: Some(Arc::clone(key)), ..over(memory.clone()) } }

fn key() -> Result<Arc<StateKey>, StateFailure> { StateKey::generate().expose_secret().parse().map(Arc::new) }

async fn object_count(environment: &Partition) -> Result<usize, StateFailure> { Ok(environment.store.list(&environment.root).await?.len()) }
