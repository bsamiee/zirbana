use core::assert_matches;
use std::collections::BTreeSet;

use jiff::Timestamp;
use serde_json::json;
use zirbana_state::records::{Fingerprint, Intent, Outcome, Revision};
use zirbana_state::{Snapshot, StateFailure};

use crate::{Reply, Services, environments, holder, writing};

// --- [TESTS] ---------------------------------------------------------------------------

const AT: Timestamp = Timestamp::UNIX_EPOCH;

fn size(size: u8) -> Intent<Services> { Intent::new(json!({ "size": size })) }

#[test]
fn a_request_belongs_to_its_address() -> Result<(), StateFailure> {
    let (mut state, address) = (Snapshot::<Services>::default(), "database".to_owned());
    let first = state.intend(address.clone(), "create".into(), size(1), (), AT)?;
    assert_eq!(state.intend(address.clone(), "create".into(), size(1), (), AT)?, first, "an equal intent resumes the open request");
    assert_matches!(state.intend(address.clone(), "create".into(), size(2), (), AT), Err(StateFailure::Conflict { .. }), "a different intent waits for the open request");
    state.receive(first, Reply::Accepted("db-1".into()))?;
    assert_matches!(state.finish(first, Outcome::Applied, AT), Err(StateFailure::Conflict { .. }), "a receipt of unfinished work cannot settle a request as applied");
    assert_matches!(state.receive(first, Reply::Ready("db-2".into())), Err(StateFailure::Conflict { .. }), "a receipt cannot name another object");
    state.complete(first, Some(Reply::Ready("db-1".into())), Some([("host".into(), "10.0.0.1".into())].into()), AT)?;
    let second = state.intend(address, "create".into(), size(1), (), AT)?;
    assert_ne!(second, first, "a settled request gives way to a new one, so drift can be repaired");
    assert_eq!(state.request(first).map(|request| request.outputs.len()), Some(1), "a settled request keeps its outputs for the plan that resumes it");
    state.complete(second, Some(Reply::Ready("db-2".into())), Some([].into()), AT)?;
    state.complete(first, Some(Reply::Ready("db-1".into())), Some([].into()), AT)?;
    assert_eq!(state.record(&"database".into()).and_then(|record| record.request), Some(second), "repeating an older completion leaves the later record in place");
    Ok(())
}

#[test]
fn an_operator_settles_a_request_without_an_answer() -> Result<(), StateFailure> {
    let mut state = Snapshot::<Services>::default();
    let absent = state.intend("disk".into(), "create".into(), size(1), (), AT)?;
    state.dispatch(absent, AT)?;
    state.finish(absent, Outcome::Absent, AT)?;
    let found = state.intend("disk".into(), "create".into(), size(1), (), AT)?;
    state.receive(found, Reply::Ready("disk-9".into()))?;
    state.finish(found, Outcome::Found, AT)?;
    assert_eq!(state.record(&"disk".into()).and_then(|record| record.receipt.clone()), Some(Reply::Ready("disk-9".into())));
    assert_matches!(state.finish(found, Outcome::Absent, AT), Err(StateFailure::Conflict { .. }));
    Ok(())
}

#[test]
fn protection_outlives_a_rename_until_a_change_clears_it() -> Result<(), StateFailure> {
    let mut state = Snapshot::<Services>::default();
    let kept = state.intend("orders".into(), "create".into(), Intent { protected: true, ..size(1) }, (), AT)?;
    state.complete(kept, Some(Reply::Ready("db-1".into())), Some([].into()), AT)?;
    let app = state.intend("app".into(), "create".into(), Intent { dependencies: BTreeSet::from(["orders".into()]), ..size(1) }, (), AT)?;
    state.complete(app, Some(Reply::Ready("p-1".into())), Some([].into()), AT)?;
    state.rename(&"orders".into(), &"ledger".into())?;
    assert_eq!(state.dependents(&"ledger".into()).collect::<Vec<_>>(), ["app"]);
    assert_eq!(state.latest(&"ledger".into()).map(|request| request.id), Some(kept));
    let removal = state.intend("ledger".into(), "delete".into(), size(1), (), AT)?;
    assert_matches!(state.complete(removal, Some(Reply::Ready("db-1".into())), None, AT), Err(StateFailure::Conflict { .. }));
    Ok(())
}

#[tokio::test]
async fn releases_cover_addresses_and_keep_their_requests() -> Result<(), StateFailure> {
    let environments = environments();
    let claim = environments.claim::<Services>("production", writing(""), &holder("ann")).await?;
    let released = async |app: &str, size_of: u8| {
        let revision = Revision::new(AT);
        let request = claim.intend(app.into(), "deploy".into(), size(size_of), (), AT).await?;
        claim.complete(request, Some(Reply::Ready(app.into())), Some([].into()), AT).await?;
        claim
            .update(|state| {
                state.begin_release(revision, Fingerprint::of(&size_of)?, BTreeSet::from([app.to_owned()]), None)?;
                state.commit_release(revision)
            })
            .await?;
        Ok::<_, StateFailure>((revision, request))
    };
    let (first, second, other) = (released("web", 1).await?, released("web", 2).await?, released("api", 1).await?);
    claim.release().await?;
    let mut retained = environments.read::<Services>("production").await?;
    assert_eq!([&"web".to_owned(), &"api".to_owned()].map(|app| retained.applied(app).map(|release| release.revision)), [Some(second.0), Some(other.0)]);
    assert!(retained.request(first.1).is_some(), "a retained release keeps the request that carried it");
    assert_matches!(retained.forget_release(second.0), Err(StateFailure::Conflict { .. }));
    let next = environments.claim::<Services>("production", writing(""), &holder("ann")).await?;
    next.update(|draft| draft.forget_release(first.0)).await?;
    next.release().await?;
    let remaining = environments.read::<Services>("production").await?;
    assert_eq!([first.1, second.1, other.1].map(|request| remaining.request(request).is_some()), [false, true, true]);
    Ok(())
}
