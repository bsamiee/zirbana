use core::assert_matches;
use core::time::Duration;
use std::sync::Arc;

use object_store::memory::InMemory;
use zirbana_state::{Environment, Scope, StateFailure};

use crate::{Claim, Snapshot, environment, held, holder, over};

// --- [TESTS] ---------------------------------------------------------------------------

#[tokio::test]
async fn unrelated_claims_write_and_release_together() -> Result<(), StateFailure> {
    let environment = environment();
    let web: Claim = environment.claim(Scope::write(["app/web"]), &holder("ann")).await?;
    let api: Claim = environment.claim(Scope::write(["app/api"]), &holder("bob")).await?;
    let (first, second) = tokio::join!(web.set("app/web/process".into(), Some("w1".into())), api.set("app/api/process".into(), Some("a1".into())));
    first.and(second)?;
    let during: Snapshot = environment.inspect().await?.state;
    let released = tokio::join!(web.release(), api.release());
    released.0.and(released.1)?;
    let after = environment.inspect::<String, String>().await?;
    let both = [("app/api/process", "a1"), ("app/web/process", "w1")];
    assert_eq!((held(&during), held(&after.state), after.claims.len()), (both.to_vec(), both.to_vec(), 0));
    Ok(())
}

#[tokio::test]
async fn an_overlapping_claim_names_the_holder() -> Result<(), StateFailure> {
    let environment = environment();
    let _web: Claim = environment.claim(Scope::write(["app/web"]).reading(["database"]), &holder("ann")).await?;
    let refused = async |scope| environment.claim::<String, String>(scope, &holder("bob")).await;
    assert_matches!(refused(Scope::write(["app/web/process"])).await, Err(StateFailure::Held { holder, address, .. }) if holder.user == "ann" && address == "app/web/process");
    assert_matches!(refused(Scope::everything()).await, Err(StateFailure::Held { address, .. }) if address == "app/web");
    assert_matches!(refused(Scope::write(["database"])).await, Err(StateFailure::Held { address, .. }) if address == "database");
    assert_matches!(refused(Scope::write(["app/website"]).reading(["database"])).await, Ok(_), "a longer name is another address, and two claims can read the same one");
    Ok(())
}

#[tokio::test]
async fn a_write_outside_the_claim_is_refused() -> Result<(), StateFailure> {
    let claim: Claim = environment().claim(Scope::write(["app/web"]).reading(["app/api"]), &holder("ann")).await?;
    let refused = claim
        .update(|draft| {
            draft.set("app/web".into(), Some("w1".into()))?;
            draft.set("app/api".into(), Some("a1".into()))
        })
        .await;
    assert_matches!(refused, Err(StateFailure::Conflict { subject, .. }) if subject == "app/api");
    assert!(claim.state().is_empty(), "a refused change leaves nothing behind");
    Ok(())
}

#[tokio::test]
async fn a_takeover_keeps_the_values_and_fences_the_holder() -> Result<(), StateFailure> {
    let environment = environment();
    let lost: Claim = environment.claim(Scope::write(["app/web"]), &holder("ann")).await?;
    lost.set("app/web".into(), Some("ordered".into())).await?;
    let ended = environment.take_over(&Scope::write(["app"])).await?;
    let claim: Claim = environment.claim(Scope::write(["app/web"]), &holder("bob")).await?;
    let late = [lost.set("app/web".into(), Some("ready".into())).await, lost.require_current().await, lost.release().await];
    assert_eq!(ended.into_iter().map(|holder| holder.user).collect::<Vec<_>>(), ["ann"]);
    assert_eq!(held(&claim.state()), [("app/web", "ordered")]);
    assert_matches!(late, [Err(StateFailure::Ended { .. }), Err(StateFailure::Ended { .. }), Err(StateFailure::Ended { .. })]);
    claim.release().await?;
    assert_matches!(lost.set("app/web".into(), Some("ready".into())).await, Err(StateFailure::Ended { .. }), "the takeover outlives the claim that followed it");
    Ok(())
}

#[tokio::test]
async fn a_claim_nobody_renews_gives_way_by_the_clock_of_the_store() -> Result<(), StateFailure> {
    let environment = Environment { lease: Duration::from_millis(300), ..over(Arc::new(InMemory::new())) };
    let renewed: Claim = environment.claim(Scope::write(["app/web"]), &holder("ann")).await?;
    tokio::time::sleep(Duration::from_millis(700)).await;
    let refused = environment.claim::<String, String>(Scope::write(["app/web"]), &holder("bob")).await;
    assert_matches!(refused, Err(StateFailure::Held { .. }), "a running holder renews its claim");
    drop(renewed);
    tokio::time::sleep(Duration::from_millis(700)).await;
    environment.claim::<String, String>(Scope::write(["app/web"]), &holder("bob")).await?.release().await
}

#[tokio::test]
async fn a_plan_survives_unrelated_changes_and_resumes_its_own() -> Result<(), StateFailure> {
    let environment = environment();
    let setup: Claim = environment.claim(Scope::everything(), &holder("ann")).await?;
    setup.set("app/web".into(), Some("w1".into())).await?;
    setup.set("app/api".into(), Some("a1".into())).await?;
    setup.release().await?;
    let planned = environment.inspect::<String, String>().await?.state.within(&Scope::write(["app/web"])).basis()?;
    let other: Claim = environment.claim(Scope::write(["app/api"]), &holder("bob")).await?;
    other.set("app/api".into(), Some("a2".into())).await?;
    other.release().await?;
    let resumed: Claim = environment.claim(Scope::write(["app/web"]), &holder("ann")).await?;
    resumed.require_basis(&planned, |_, _| false).await?;
    resumed.set("app/web".into(), Some("w2".into())).await?;
    resumed.require_basis(&planned, |_, value| value == "w2").await?;
    assert_matches!(resumed.require_basis(&planned, |_, _| false).await, Err(StateFailure::Changed { address, .. }) if address == "app/web");
    Ok(())
}
