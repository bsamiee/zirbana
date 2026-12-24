#![feature(default_field_values)]

use std::collections::BTreeMap;
use std::sync::Arc;

use jiff::Timestamp;
use object_store::memory::InMemory;
use object_store::path::Path;
use serde::{Deserialize, Serialize};
use serde_json::Value;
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

impl Model for Services {
    type Account = String;
    type Action = String;
    type Address = String;
    type Basis = ();
    type Inputs = Value;
    type Outputs = BTreeMap<String, String>;
    type Receipt = Reply;

    fn contains(parent: &String, child: &String) -> bool { parent.is_empty() || child.strip_prefix(parent.as_str()).is_some_and(|rest| rest.is_empty() || rest.starts_with('/')) }

    fn follows(held: &[Reply], next: &Reply) -> bool {
        let id = |reply: &Reply| match reply {
            Reply::Accepted(id) | Reply::Ready(id) => id.clone(),
        };
        held.iter().all(|held| id(held) == id(next))
    }

    fn completes(receipt: &Reply) -> bool { matches!(receipt, Reply::Ready(_)) }
}

pub(crate) fn holder(user: &str) -> Holder { Holder { user: user.into(), host: "runner".into(), program: "deployer 1.0".into(), command: "apply production".into(), started: Timestamp::UNIX_EPOCH } }

pub(crate) fn over(store: impl Store + 'static) -> Environments { Environments { store: Arc::new(store), prefix: Path::from("shop"), .. } }

pub(crate) fn environments() -> Environments { over(InMemory::new()) }

pub(crate) fn writing(address: &str) -> Scope<Services> { Scope::write([address.to_owned()]) }
