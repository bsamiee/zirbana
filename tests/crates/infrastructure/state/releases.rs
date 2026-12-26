use core::assert_matches;
use std::collections::BTreeSet;

use jiff::Timestamp;
use zirbana_state::{Scope, StateFailure, records::Revision};
use zirbana_state_tests::{Memory, holder, over};

// --- [TESTS] ---------------------------------------------------------------------------

#[tokio::test]
async fn releases_cover_addresses_and_keep_their_values() -> Result<(), StateFailure> {
    let environment = over(Memory::default());
    let claim = environment.claim::<String, String>(Scope::everything(), &holder("ann")).await?;
    let release = async |app: &str, version: &str| {
        let revision = Revision::new(Timestamp::UNIX_EPOCH);
        claim
            .update(|draft| {
                draft.set(format!("{app}/process"), Some(version.to_owned()))?;
                draft.release(revision, BTreeSet::from([app.to_owned()])).map(|()| revision)
            })
            .await
    };
    let (first, second, api) = (release("web", "w1").await?, release("web", "w2").await?, release("api", "a1").await?);
    claim.release().await?;
    let next = environment.claim::<String, String>(Scope::write(["web"]), &holder("ann")).await?;
    let web = next.state();
    let history = web.releases().map(|saved| (saved.revision, saved.values.values().map(|value| value.as_str()).collect::<Vec<_>>())).collect::<Vec<_>>();
    assert_eq!(history, [(second, vec!["w2"]), (first, vec!["w1"])], "web releases newest first");
    let outside = BTreeSet::from(["api".to_owned()]);
    assert_matches!(next.update(|draft| draft.release(Revision::new(Timestamp::UNIX_EPOCH), outside)).await, Err(StateFailure::Conflict { .. }), "a claim releases its own addresses alone");
    next.update(|draft| draft.forget(first)).await?;
    next.release().await?;
    let state = environment.inspect::<String, String>().await?.state;
    assert_eq!(state.releases().map(|saved| saved.revision).collect::<Vec<_>>(), [api, second]);
    assert_eq!(["web/process", "api"].map(|address| state.applied(&address.to_owned()).map(|saved| saved.revision)), [Some(second), Some(api)]);
    Ok(())
}
