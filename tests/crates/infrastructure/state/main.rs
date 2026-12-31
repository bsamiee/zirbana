#![feature(default_field_values, nonpoison_mutex, sync_nonpoison)]

use std::{collections::BTreeMap, sync::Arc};

use object_store::path::Path;
use secrecy::ExposeSecret;
use zirbana_state::{Partition, Replaceable, Scope, Snapshot, StateFailure, StateKey, Value};
use zirbana_state_tests::{Memory, holder, over};

// --- [MODULES] -------------------------------------------------------------------------

mod attachments;
mod claims;
mod documents;
mod exchange;
mod host;
mod model;
mod readers;
mod stores;
mod transfers;
mod tree;

// --- [OPERATIONS] ----------------------------------------------------------------------

fn encrypted(memory: &Memory, key: &Arc<StateKey>) -> Partition { Partition { key: Some(Arc::clone(key)), ..over(memory.clone()) } }

fn key() -> Result<Arc<StateKey>, StateFailure> { StateKey::generate().expose_secret().parse().map(Arc::new) }

fn replaceable(memory: &Memory) -> (Arc<Replaceable>, Partition) {
    let store = Arc::new(Replaceable::new(Arc::new(memory.clone())));
    (Arc::clone(&store), Partition { store, ..over(memory.clone()) })
}

async fn begun(memory: &Memory) -> Result<Partition, StateFailure> {
    let environment = over(memory.clone());
    Partition { root: Path::from("shop"), ..environment.clone() }.claim::<String, u8>(Scope::default(), &holder("first")).await?.release().await?;
    Ok(environment)
}

fn values<V: Copy + Value>(state: &Snapshot<String, V>) -> BTreeMap<&str, V> { state.iter().map(|(address, value)| (address.as_str(), *value)).collect() }

async fn object_count(environment: &Partition) -> Result<usize, StateFailure> { Ok(environment.store.list(&environment.root).await?.len()) }

async fn keeps_head_and_checkpoint(environment: &Partition) -> Result<(), StateFailure> {
    environment.take_over(&Scope::everything()).await?;
    let claim = environment.claim::<String, serde_json::Value>(Scope::everything(), &holder("last")).await?;
    claim.set("last".to_owned(), Some(true.into())).await?;
    claim.release().await?;
    assert_eq!(object_count(environment).await?, 2, "{environment} keeps a head and the checkpoint it names");
    Ok(())
}
