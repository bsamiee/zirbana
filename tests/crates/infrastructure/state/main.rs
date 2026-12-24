#![feature(default_field_values)]

use std::sync::Arc;

use jiff::Timestamp;
use object_store::memory::InMemory;
use object_store::path::Path;
use zirbana_state::{Environment, Holder, Store};

mod claims;
mod readers;
mod records;
mod stores;
mod transfers;

// --- [FIXTURES] ------------------------------------------------------------------------

pub(crate) type Claim = zirbana_state::Claim<String, String>;

pub(crate) type Snapshot = zirbana_state::Snapshot<String, String>;

pub(crate) fn holder(user: &str) -> Holder { Holder { user: user.into(), host: "runner".into(), program: "deployer 1.0".into(), command: "apply production".into(), started: Timestamp::UNIX_EPOCH } }

pub(crate) fn over(store: impl Store + 'static) -> Environment { Environment { store: Arc::new(store), root: Path::from("shop/production"), .. } }

pub(crate) fn environment() -> Environment { over(InMemory::new()) }

pub(crate) fn held(state: &Snapshot) -> Vec<(&str, &str)> { state.iter().map(|(address, value)| (address.as_str(), value.as_str())).collect() }
