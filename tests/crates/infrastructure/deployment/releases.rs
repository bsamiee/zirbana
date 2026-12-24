use core::assert_matches;
use core::error::Error;
use std::collections::{BTreeMap, BTreeSet};

use jiff::Timestamp;
use serde_json::Value;
use uuid::Uuid;
use zirbana::literal;
use zirbana::reference::Address;
use zirbana_deployment::state::{DeploymentIdentity, Snapshot};
use zirbana_provisioning::execution::Outputs;
use zirbana_provisioning::graph::Action;
use zirbana_state::StateFailure;
use zirbana_state::records::{Fingerprint, Revision};

// --- [TESTS] ---------------------------------------------------------------------------

#[test]
fn a_committed_release_names_the_request_each_app_runs() -> Result<(), Box<dyn Error>> {
    let mut state = Snapshot::default();
    let [first, second] = [(1, 1_795_592_607), (2, 1_795_592_707)].map(|(id, at)| Revision { at: Timestamp::constant(at, 0), id: Uuid::from_u128(id) });
    let [first, second] =
        [(first, "first"), (second, "second")].map(|(revision, text)| Ok::<_, serde_json::Error>(DeploymentIdentity { revision, fingerprint: Fingerprint::of(&text)?, source: None }));
    let (first, second, web) = (first?, second?, "app:web/release".parse::<Address>()?);
    let whole = BTreeSet::from(["release".parse::<Address>()?]);
    let run = |held: &mut Snapshot, identity: &DeploymentIdentity, work: &str| {
        held.begin_release(identity, &whole)?;
        let record = held.records.entry(web.clone()).or_default();
        let request = record.intend(Action::Update, work.into(), Value::Bool(true));
        record.complete(Outputs::default());
        held.commit_release(&whole).map(|_| BTreeMap::from([(literal!(Name, "web"), request)]))
    };
    let released = run(&mut state, &first, "first")?;
    let replaced = run(&mut state, &second, "second")?;
    let repaired = run(&mut state, &second, "repaired")?;
    let held = state.history().map(|committed| (committed.release, committed.apps)).collect::<Vec<_>>();
    assert_eq!(held, [(second.clone(), repaired), (first.clone(), released)], "another commit of one release takes the place of {replaced:?}");

    let reused = DeploymentIdentity { fingerprint: second.fingerprint, ..first };
    assert_matches!(state.begin_release(&reused, &whole), Err(StateFailure::Conflict { .. }));
    assert_eq!((state.pending(), state.applied()), (None, Some(&second)));
    Ok(())
}
