use core::assert_matches;
use core::time::Duration;
use std::collections::BTreeSet;

use jiff::Timestamp;
use object_store::memory::InMemory;
use serde_json::json;
use zirbana_state::records::Intent;
use zirbana_state::{Claim, Scope, StateFailure};

use crate::{Reply, Services, environments, holder, over, writing};

// --- [TESTS] ---------------------------------------------------------------------------

async fn provisioned(claim: &Claim<Services>, address: &str, id: &str) -> Result<(), StateFailure> {
    let request = claim.intend(address.into(), "create".into(), Intent::new(json!({ "size": 1 })), (), Timestamp::UNIX_EPOCH).await?;
    claim.dispatch(request, Timestamp::UNIX_EPOCH).await?;
    claim.receive(request, Reply::Accepted(id.into())).await?;
    claim.complete(request, Some(Reply::Ready(id.into())), Some([("url".into(), format!("https://{id}"))].into()), Timestamp::UNIX_EPOCH).await
}

#[tokio::test]
async fn unrelated_claims_write_and_release_together() -> Result<(), StateFailure> {
    let environments = environments();
    let (ann, bob) = (holder("ann"), holder("bob"));
    let web = environments.claim::<Services>("production", writing("app/web"), &ann).await?;
    let api = environments.claim::<Services>("production", writing("app/api"), &bob).await?;
    let (first, second) = tokio::join!(provisioned(&web, "app/web/process", "w1"), provisioned(&api, "app/api/process", "a1"));
    first.and(second)?;
    let during = environments.read::<Services>("production").await?;
    let released = tokio::join!(web.release(), api.release());
    released.0.and(released.1)?;
    let after = environments.inspect::<Services>("production").await?;
    let recorded = |state: &zirbana_state::Snapshot<Services>| state.records().map(|(address, _)| address.clone()).collect::<Vec<_>>();
    let both = vec!["app/api/process".to_owned(), "app/web/process".to_owned()];
    assert_eq!((recorded(&during), after.map(|held| (recorded(&held.state), held.claims.len()))), (both.clone(), Some((both, 0))));
    Ok(())
}

#[tokio::test]
async fn an_overlapping_claim_names_the_holder() -> Result<(), StateFailure> {
    let environments = environments();
    let _database = environments.claim::<Services>("production", Scope { write: BTreeSet::from(["app/web".into()]), read: BTreeSet::from(["database".into()]) }, &holder("ann")).await?;
    let inside = environments.claim::<Services>("production", writing("app/web/process"), &holder("bob")).await;
    let changed = environments.claim::<Services>("production", writing("database"), &holder("bob")).await;
    let shared = environments.claim::<Services>("production", Scope { write: BTreeSet::from(["app/api".into()]), read: BTreeSet::from(["database".into()]) }, &holder("bob")).await;
    assert_matches!(inside, Err(StateFailure::Held { holder, address, .. }) if holder.user == "ann" && address == "app/web/process");
    assert_matches!(changed, Err(StateFailure::Held { address, .. }) if address == "database");
    assert_matches!(shared, Ok(_), "two claims can read the same address");
    Ok(())
}

#[tokio::test]
async fn a_write_outside_the_claim_is_refused() -> Result<(), StateFailure> {
    let environments = environments();
    let claim = environments.claim::<Services>("production", writing("app/web"), &holder("ann")).await?;
    let refused = claim.intend("app/api".into(), "create".into(), Intent::new(json!(null)), (), Timestamp::UNIX_EPOCH).await;
    assert_matches!(refused, Err(StateFailure::Unclaimed { address }) if address == "app/api");
    assert_eq!(claim.state().requests().count(), 0);
    Ok(())
}

#[tokio::test]
async fn a_takeover_keeps_the_record_and_fences_the_holder() -> Result<(), StateFailure> {
    let environments = environments();
    let lost = environments.claim::<Services>("production", writing("app/web"), &holder("ann")).await?;
    let request = lost.intend("app/web".into(), "create".into(), Intent::new(json!(1)), (), Timestamp::UNIX_EPOCH).await?;
    let ended = environments.take_over::<Services>("production", ["app".to_owned()]).await?;
    let claim = environments.claim::<Services>("production", writing("app/web"), &holder("bob")).await?;
    let late = [lost.receive(request, Reply::Accepted("w1".into())).await, lost.require_current().await, lost.release().await];
    assert_eq!(ended.into_iter().map(|holder| holder.user).collect::<Vec<_>>(), ["ann"]);
    assert_eq!(claim.state().latest(&"app/web".into()).map(|open| (open.id, open.is_open())), Some((request, true)));
    assert_matches!(late, [Err(StateFailure::Ended { .. }), Err(StateFailure::Ended { .. }), Err(StateFailure::Ended { .. })]);
    claim.release().await?;
    assert_matches!(lost.receive(request, Reply::Accepted("w1".into())).await, Err(StateFailure::Ended { .. }), "the takeover outlives the claim that followed it");
    Ok(())
}

#[tokio::test]
async fn a_claim_nobody_renews_gives_way_by_the_clock_of_the_store() -> Result<(), StateFailure> {
    let memory = std::sync::Arc::new(InMemory::new());
    let environments = zirbana_state::Environments { lease: Duration::from_millis(300), ..over(std::sync::Arc::clone(&memory)) };
    let renewed = environments.claim::<Services>("production", writing("app/web"), &holder("ann")).await?;
    tokio::time::sleep(Duration::from_millis(700)).await;
    assert_matches!(environments.claim::<Services>("production", writing("app/web"), &holder("bob")).await, Err(StateFailure::Held { .. }), "a running holder renews its claim");
    drop(renewed);
    tokio::time::sleep(Duration::from_millis(700)).await;
    environments.claim::<Services>("production", writing("app/web"), &holder("bob")).await?.release().await
}

#[tokio::test]
async fn a_plan_survives_unrelated_releases_and_resumes_its_own() -> Result<(), StateFailure> {
    let environments = environments();
    let setup = environments.claim::<Services>("production", writing(""), &holder("ann")).await?;
    provisioned(&setup, "app/web", "w1").await?;
    provisioned(&setup, "app/api", "a1").await?;
    setup.release().await?;
    let planned = environments.read::<Services>("production").await?.within(Some(&writing("app/web"))).basis()?;
    let other = environments.claim::<Services>("production", writing("app/api"), &holder("bob")).await?;
    let request = other.intend("app/api".into(), "resize".into(), Intent::new(json!({ "size": 2 })), (), Timestamp::UNIX_EPOCH).await?;
    other.complete(request, Some(Reply::Ready("a1".into())), Some([].into()), Timestamp::UNIX_EPOCH).await?;
    other.release().await?;
    let interrupted = environments.claim::<Services>("production", writing("app/web"), &holder("ann")).await?;
    interrupted.require_basis(&planned, |_| false).await?;
    let own = interrupted.intend("app/web".into(), "resize".into(), Intent::new(json!({ "size": 3 })), (), Timestamp::UNIX_EPOCH).await?;
    interrupted.complete(own, Some(Reply::Ready("w1".into())), Some([].into()), Timestamp::UNIX_EPOCH).await?;
    interrupted.release().await?;
    let resumed = environments.claim::<Services>("production", writing("app/web"), &holder("ann")).await?;
    resumed.require_basis(&planned, |carried| carried.id == own).await?;
    assert_matches!(resumed.require_basis(&planned, |_| false).await, Err(StateFailure::Changed { address, .. }) if address == "app/web");
    Ok(())
}
