use core::assert_matches;
use std::collections::BTreeSet;

use jiff::Timestamp;
use zirbana_state::{Scope, StateFailure, records::Revision};
use zirbana_state_tests::{Memory, holder, over};

use crate::entries;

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
    let partial = environment.claim::<String, String>(Scope::write(["web"]).except(["web/process"]), &holder("ann")).await?;
    let web = || BTreeSet::from(["web".to_owned()]);
    assert_matches!(partial.update(|draft| draft.release(Revision::new(Timestamp::UNIX_EPOCH), web())).await, Err(StateFailure::Conflict { .. }), "a release without a value it covers");
    assert_matches!(partial.update(|draft| draft.forget(second)).await, Err(StateFailure::Conflict { .. }), "a value of somebody else");
    partial.release().await?;
    let state = environment.inspect::<String, String>().await?.state;
    assert_eq!(state.releases().map(|saved| saved.revision).collect::<Vec<_>>(), [api, second]);
    assert_eq!(["web/process", "api"].map(|address| state.applied(&address.to_owned()).map(|saved| saved.revision)), [Some(second), Some(api)]);
    Ok(())
}

#[tokio::test]
async fn replacing_a_snapshot_takes_over_its_values_and_releases() -> Result<(), StateFailure> {
    let [source, target] = [Memory::default(), Memory::default()].map(over);
    let [first, second, former] = [(); 3].map(|()| Revision::new(Timestamp::UNIX_EPOCH));
    let app = || BTreeSet::from(["app".to_owned()]);
    let current = source.claim::<String, String>(Scope::everything(), &holder("ann")).await?;
    current
        .update(|draft| {
            draft.set("app/web".to_owned(), Some("w1".to_owned()))?;
            draft.release(first, app())?;
            draft.set("app/web".to_owned(), Some("w2".to_owned()))?;
            draft.release(second, app())
        })
        .await?;
    let next = current.state();
    current.release().await?;
    let claim = target.claim::<String, String>(Scope::write(["app", "db"]), &holder("ann")).await?;
    claim
        .update(|draft| {
            draft.set("db".to_owned(), Some("d1".to_owned()))?;
            draft.release(former, app())
        })
        .await?;
    claim.update(|draft| draft.replace(&next)).await?;
    claim.release().await?;
    let narrow = target.claim::<String, String>(Scope::write(["db"]), &holder("ann")).await?;
    assert_matches!(narrow.update(|draft| draft.replace(&next)).await, Err(StateFailure::Conflict { .. }), "it would write values of others");
    narrow.release().await?;
    let state = target.inspect::<String, String>().await?.state;
    assert_eq!((entries(&state), state.releases().map(|release| release.revision).collect::<Vec<_>>()), (vec![("app/web", "w2")], vec![second, first]));
    Ok(())
}
