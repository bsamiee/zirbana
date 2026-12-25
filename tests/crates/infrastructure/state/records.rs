use core::assert_matches;
use std::collections::BTreeSet;

use jiff::Timestamp;
use zirbana_state::records::Revision;
use zirbana_state::{Scope, StateFailure};
use zirbana_state_tests::{Memory, holder, over};

use crate::Claim;

// --- [TESTS] ---------------------------------------------------------------------------

#[tokio::test]
async fn releases_cover_addresses_and_keep_their_values() -> Result<(), StateFailure> {
    let environment = over(Memory::default());
    let claim: Claim = environment.claim(Scope::everything(), &holder("ann")).await?;
    let released = async |app: &str, version: &str| {
        let revision = Revision::new(Timestamp::UNIX_EPOCH);
        let change = claim.update(|draft| {
            draft.set(format!("{app}/process"), Some(version.to_owned()))?;
            draft.release(revision, BTreeSet::from([app.to_owned()]))
        });
        change.await.map(|()| revision)
    };
    let (first, second, other) = (released("web", "w1").await?, released("web", "w2").await?, released("api", "a1").await?);
    claim.release().await?;
    let next: Claim = environment.claim(Scope::write(["web"]), &holder("ann")).await?;
    assert_eq!(next.state().releases().map(|release| release.revision).collect::<Vec<_>>(), [second, first], "a claim reads the releases of its addresses, newest first");
    let kept = next.state().releases().map(|release| release.values.values().map(ToString::to_string).collect()).collect::<Vec<Vec<_>>>();
    assert_eq!(kept, [["w2"], ["w1"]]);
    let theirs = BTreeSet::from(["api".to_owned()]);
    assert_matches!(next.update(|draft| draft.release(Revision::new(Timestamp::UNIX_EPOCH), theirs)).await, Err(StateFailure::Conflict { .. }), "a claim releases its own addresses alone");
    next.update(|draft| draft.forget(first)).await?;
    next.release().await?;
    let state = environment.inspect::<String, String>().await?.state;
    assert_eq!(state.releases().map(|release| release.revision).collect::<Vec<_>>(), [other, second]);
    assert_eq!(["web/process", "api"].map(|address| state.applied(&address.to_owned()).map(|release| release.revision)), [Some(second), Some(other)]);
    Ok(())
}
