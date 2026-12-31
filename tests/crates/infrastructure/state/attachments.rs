use core::assert_matches;
use std::collections::BTreeSet;
use std::sync::Arc;

use rstest::rstest;
use zirbana_faults::{Fault, SweepError, sweep};
use zirbana_state::{Blob, Claim, Partition, Scope, StateFailure};
use zirbana_state_tests::{Memory, holder, over};

use crate::replaceable;

// --- [VALUES] --------------------------------------------------------------------------

const ARCHIVE: &[u8] = b"a working tree";

// --- [FIXTURES] ------------------------------------------------------------------------

async fn claimed(environment: &Partition, scope: Scope) -> Result<Claim<String, Blob>, StateFailure> { environment.claim(scope, &holder("ann")).await }

async fn save(claim: &Claim<String, Blob>, address: &str, contents: &[u8]) -> Result<Blob, StateFailure> { claim.attach(&address.to_owned(), contents.to_vec()).await }

// --- [TESTS] ---------------------------------------------------------------------------

#[tokio::test]
async fn whoever_writes_an_address_keeps_the_blobs_it_names_there_and_removes_the_others() -> Result<(), StateFailure> {
    let environment = over(Memory::default());
    let (first, second) = (claimed(&environment, Scope::write(["app"]).except(["app/web", "app/website"])).await?, claimed(&environment, Scope::write(["app/web", "app/website"])).await?);
    let (app, repeated, unused) = (save(&first, "app", ARCHIVE).await?, save(&first, "app", ARCHIVE).await?, save(&first, "app", b"unused").await?);
    let (web, website) = (save(&second, "app/web", ARCHIVE).await?, save(&second, "app/website", ARCHIVE).await?);
    assert_eq!(app, repeated, "equal contents are stored once");
    let refused = [save(&first, "app/web", ARCHIVE).await.map(drop), second.retain_attached(&"app".to_owned(), &BTreeSet::new()).await];
    assert_matches!(refused, [Err(StateFailure::Conflict { .. }), Err(StateFailure::Conflict { .. })], "each reaches what another claim writes");
    first.retain_attached(&"app".to_owned(), &BTreeSet::from([app.clone()])).await?;
    second.retain_attached(&"app/web".to_owned(), &BTreeSet::new()).await?;
    for (blob, expected) in [(app, Some(ARCHIVE)), (unused, None), (web, None), (website, Some(ARCHIVE))] {
        assert_eq!(environment.open(&blob).await.ok().as_deref(), expected, "{blob:?}");
    }
    first.release().await?;
    second.release().await
}

#[rstest]
#[case::of_what_nobody_names(async |claim: Claim<String, Blob>| claim.retain_attached(&"run".to_owned(), &BTreeSet::new()).await)]
#[case::by_a_reset(async |claim: Claim<String, Blob>| claim.reset().await)]
#[tokio::test(start_paused = true)]
async fn a_late_removal_leaves_the_blobs_of_the_next_claim(#[case] removing: impl AsyncFn(Claim<String, Blob>) -> Result<(), StateFailure>) -> Result<(), SweepError<StateFailure>> {
    sweep(Fault::DelayedRequest, 1, async |point| {
        let memory = Memory::default();
        let ((store, former), environment) = (replaceable(&memory), over(memory.clone()));
        let claim = claimed(&former, Scope::everything()).await?;
        save(&claim, "run", ARCHIVE).await?;
        store.replace(Arc::new(memory.behind(point)));
        let succeeding = async {
            environment.take_over(&Scope::everything()).await?;
            let next = claimed(&environment, Scope::everything()).await?;
            let blob = save(&next, "run", ARCHIVE).await?;
            next.release().await.map(|()| blob)
        };
        let (_, blob) = point.preempt(removing(claim), succeeding).await;
        assert_eq!(environment.open(&blob?).await?, ARCHIVE, "{point}");
        Ok(())
    })
    .await
}
