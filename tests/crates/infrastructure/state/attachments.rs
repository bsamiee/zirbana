use core::assert_matches;
use std::collections::BTreeSet;

use zirbana_faults::preempt_after;
use zirbana_state::{Blob, Claim, Partition, Scope, StateFailure};
use zirbana_state_tests::{Memory, holder, over};

use crate::{encrypted, key};

// --- [VALUES] --------------------------------------------------------------------------

const ARCHIVE: &[u8] = b"a working tree";

// --- [FIXTURES] ------------------------------------------------------------------------

fn run() -> String { "run".to_owned() }

async fn claimed(environment: &Partition) -> Result<Claim<String, Blob>, StateFailure> { environment.claim(Scope::everything(), &holder("ann")).await }

async fn save(claim: &Claim<String, Blob>, contents: &[u8]) -> Result<Blob, StateFailure> { claim.attach(&run(), contents.to_vec()).await }

// --- [TESTS] ---------------------------------------------------------------------------

#[tokio::test]
async fn a_claim_keeps_the_blobs_it_names() -> Result<(), StateFailure> {
    let environment = over(Memory::default());
    let claim = claimed(&environment).await?;
    let (source, repeated, unused) = (save(&claim, ARCHIVE).await?, save(&claim, ARCHIVE).await?, save(&claim, b"unused").await?);
    assert_eq!(source, repeated, "equal contents are stored once");
    claim.retain_attached(&run(), &BTreeSet::from([source.clone()])).await?;
    assert_eq!(environment.open(&source).await?, ARCHIVE);
    assert_matches!(environment.open(&unused).await, Err(StateFailure::Altered { .. }));
    claim.release().await
}

#[tokio::test]
async fn attachments_belong_to_whoever_writes_their_address() -> Result<(), StateFailure> {
    let environment = over(Memory::default());
    let claiming = async |scope: Scope| environment.claim::<String, Blob>(scope, &holder("ann")).await;
    let saving = async |claim: &Claim<String, Blob>, address: &str| claim.attach(&address.to_owned(), ARCHIVE.to_vec()).await;
    let (first, second) = (claiming(Scope::write(["app"]).except(["app/web", "app/website"])).await?, claiming(Scope::write(["app/web", "app/website"])).await?);
    let (app, web, website) = (saving(&first, "app").await?, saving(&second, "app/web").await?, saving(&second, "app/website").await?);
    let refused = [saving(&first, "app/web").await.map(drop), second.retain_attached(&"app".to_owned(), &BTreeSet::new()).await];
    assert_matches!(refused, [Err(StateFailure::Conflict { .. }), Err(StateFailure::Conflict { .. })], "each reaches what another claim writes");
    first.retain_attached(&"app".to_owned(), &BTreeSet::new()).await?;
    second.retain_attached(&"app/web".to_owned(), &BTreeSet::new()).await?;
    for (blob, is_kept) in [(app, false), (web, false), (website, true)] {
        assert_eq!(environment.open(&blob).await.is_ok(), is_kept, "{blob:?}");
    }
    first.release().await?;
    second.release().await
}

#[tokio::test]
async fn a_late_removal_leaves_the_blobs_of_the_next_claim() -> Result<(), StateFailure> {
    for resets in [true, false] {
        for polls in 0.. {
            let environment = over(Memory::default());
            let claim = claimed(&environment).await?;
            save(&claim, ARCHIVE).await?;
            let removing = async { if resets { claim.reset().await } else { claim.retain_attached(&run(), &BTreeSet::new()).await } };
            let saving = async {
                environment.take_over(&Scope::everything()).await?;
                let next = claimed(&environment).await?;
                let blob = save(&next, ARCHIVE).await?;
                next.release().await.map(|()| blob)
            };
            let (_, blob, is_removed_first) = preempt_after(polls, removing, saving).await;
            assert_eq!(environment.open(&blob?).await.ok().as_deref(), Some(ARCHIVE), "after {polls} polls, resets: {resets}");
            if is_removed_first {
                break;
            }
        }
    }
    Ok(())
}

#[tokio::test]
async fn a_blob_opens_for_a_later_reader_and_moves_with_its_state() -> Result<(), StateFailure> {
    let (ann, bob, origin, destination) = (key()?, key()?, Memory::default(), Memory::default());
    let (from, to) = (encrypted(&origin, &ann), encrypted(&destination, &bob));
    let claim = claimed(&from).await?;
    claim.set(run(), Some(save(&claim, ARCHIVE).await?)).await?;
    claim.release().await?;
    let ended = claimed(&from.child("runs")).await?;
    let input = save(&ended, b"the input of a run that ended").await?;
    ended.release().await?;
    from.share(&(ann.readers() | bob.readers()), &holder("ann"), &[]).await?;
    encrypted(&origin, &bob).transfer(&to, &holder("bob"), &[]).await?;
    let moved = to.inspect::<String, Blob>().await?.state.get(&run()).cloned().ok_or_else(|| StateFailure::conflict(&to, "lost its blob"))?;
    assert_eq!(to.open(&moved).await?, ARCHIVE);
    assert_eq!(to.child("runs").open(&input).await?, b"the input of a run that ended", "a blob beside no record");
    Ok(())
}
