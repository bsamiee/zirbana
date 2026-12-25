mod claims;
mod readers;
mod records;
mod recovery;
mod transfers;

use core::time::Duration;

use zirbana_state::{Environment, StateFailure};

// --- [VALUES] --------------------------------------------------------------------------

const LEASE: Duration = Duration::from_secs(60);

// --- [FIXTURES] ------------------------------------------------------------------------

type Claim = zirbana_state::Claim<String, String>;

type Snapshot = zirbana_state::Snapshot<String, String>;

fn held(state: &Snapshot) -> Vec<(&str, &str)> { state.iter().map(|(address, value)| (address.as_str(), value.as_str())).collect() }

async fn objects(environment: &Environment) -> Result<usize, StateFailure> { Ok(environment.store.list(&environment.root).await?.len()) }
