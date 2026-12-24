#![feature(default_field_values)]

use std::collections::BTreeMap;
use std::sync::Arc;

use jiff::Timestamp;
use object_store::memory::InMemory;
use object_store::path::Path;
use serde::{Deserialize, Serialize};
use serde_json::Value;
use zirbana_state::records::Receipt;
use zirbana_state::{Environments, Holder, Model, Scope, Store};

mod claims;
mod readers;
mod records;
mod stores;
mod transfers;

// --- [FIXTURES] ------------------------------------------------------------------------

#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct Services;

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub(crate) enum Reply {
    Accepted(String),
    Ready(String),
}

impl Receipt for Reply {
    fn follows(&self, held: &[Self]) -> bool {
        held.iter().all(|held| {
            let (Self::Accepted(held) | Self::Ready(held)) = held;
            let (Self::Accepted(next) | Self::Ready(next)) = self;
            held == next
        })
    }

    fn completes(&self) -> bool { matches!(self, Self::Ready(_)) }
}

impl Model for Services {
    type Account = String;
    type Action = String;
    type Address = String;
    type Basis = ();
    type Inputs = Value;
    type Outputs = BTreeMap<String, String>;
    type Receipt = Reply;
}

pub(crate) fn holder(user: &str) -> Holder { Holder { user: user.into(), host: "runner".into(), program: "deployer 1.0".into(), command: "apply production".into(), started: Timestamp::UNIX_EPOCH } }

pub(crate) fn over(store: impl Store + 'static) -> Environments { Environments { store: Arc::new(store), prefix: Path::from("shop"), .. } }

pub(crate) fn environments() -> Environments { over(InMemory::new()) }

pub(crate) fn writing(address: &str) -> Scope<String> { Scope::write([address.to_owned()]) }
