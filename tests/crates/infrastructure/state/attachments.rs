use core::assert_matches;
use core::ops::RangeInclusive;
use std::collections::BTreeSet;
use std::sync::Arc;

use futures::TryStreamExt;
use rstest::rstest;
use serde::{Deserialize, Serialize};
use tokio::time::sleep;
use zirbana_faults::{Broken, Fault, overtaken, sweep};
use zirbana_state::{Appender, Blob, Claim, Environment, Log, Scope, StateFailure, StateKey};
use zirbana_state_tests::{Memory, holder, over};

use crate::key;

// --- [VALUES] --------------------------------------------------------------------------

const ARCHIVE: &[u8] = b"a working tree";

// --- [TYPES] ---------------------------------------------------------------------------

#[derive(Debug, Default, Clone, Serialize, Deserialize)]
struct Run {
    source: Option<Blob>,
    progress: Log<u64>,
}

// --- [FIXTURES] ------------------------------------------------------------------------

fn run() -> String { "run".to_owned() }

fn sealed(memory: &Memory, key: &Arc<StateKey>) -> Environment { Environment { key: Some(Arc::clone(key)), ..over(memory.clone()) } }

fn found(claim: &Claim<String, Run>) -> Run { claim.found().get(&run()).cloned().unwrap_or_default() }

async fn claimed(environment: &Environment) -> Result<Claim<String, Run>, StateFailure> { environment.claim(Scope::everything(), &holder("ann")).await }

async fn attempt(claim: &Claim<String, Run>) -> Result<Appender<'_, u64>, StateFailure> {
    let earlier = found(claim);
    let (progress, appender) = claim.extend(earlier.progress).await?;
    claim.set(run(), Some(Run { progress, ..earlier })).await?;
    Ok(appender)
}

async fn recorded(environment: &Environment) -> Result<Run, StateFailure> { Ok(environment.inspect::<String, Run>().await?.state.get(&run()).cloned().unwrap_or_default()) }

async fn events(environment: &Environment, after: u64) -> Result<Vec<(u64, u64)>, StateFailure> { environment.events(&recorded(environment).await?.progress, after).try_collect().await }

fn numbered(sequences: RangeInclusive<u64>) -> Vec<(u64, u64)> { sequences.map(|sequence| (sequence, sequence)).collect() }

// --- [TESTS] ---------------------------------------------------------------------------

// --- [EVENTS]

#[tokio::test(start_paused = true)]
async fn the_next_writer_ends_a_running_one_and_continues_its_sequence() -> Result<(), StateFailure> {
    let environment = over(Memory::default());
    let first = claimed(&environment).await?;
    let mut previous = attempt(&first).await?;
    assert_eq!((previous.append(&[1, 2, 3]).await?, previous.append(&[4]).await?), (3, 4));
    environment.take_over(&Scope::everything()).await?;
    assert_matches!(previous.append(&[5]).await, Err(StateFailure::Ended { .. }), "stored, and nobody was told so");

    let second = claimed(&environment).await?;
    let mut next = attempt(&second).await?;
    assert_matches!(previous.append(&[6]).await, Err(StateFailure::Ended { .. }));
    assert_eq!((next.append(&[]).await?, next.append(&[6, 7]).await?), (5, 7));
    assert_eq!(environment.last(&recorded(&environment).await?.progress).await?, 7, "last sequence of an open log");

    let current = second.state().get(&run()).cloned().unwrap_or_default();
    let closed = second.close(current.progress).await?;
    assert_eq!(closed.end(), Some(7));
    assert_matches!(next.append(&[8]).await, Err(StateFailure::Ended { .. }));
    for after in 0..=8 {
        assert_eq!(environment.events(&closed, after).try_collect::<Vec<_>>().await?, numbered(after + 1..=7), "events after {after}");
    }
    second.release().await
}

#[rstest]
#[tokio::test(start_paused = true)]
async fn an_interrupted_append_loses_and_repeats_no_event(
    #[values(Fault::Unsent, Fault::Unanswered, Fault::Dropped, Fault::KilledBefore, Fault::KilledAfter)] fault: Fault,
) -> Result<(), Broken<StateFailure>> {
    sweep(fault, 1, async |line| {
        let memory = Memory::default();
        let environment = over(memory.behind(line));
        let appending = async {
            let claim = claimed(&environment).await?;
            let mut appender = attempt(&claim).await?;
            for event in 1..=3 {
                match appender.append(&[event]).await {
                    Err(StateFailure::Store(_)) => appender.append(&[]).await?,
                    appended => appended?,
                };
            }
            Ok::<_, StateFailure>(())
        };
        let answer = line.until_killed(appending).await;
        let recovered = over(memory);
        sleep(recovered.lease * 2).await;
        let claim = claimed(&recovered).await?;
        let mut next = attempt(&claim).await?;
        let kept = next.append(&[]).await?;
        next.append(&[kept + 1]).await?;
        claim.release().await?;
        assert_eq!(events(&recovered, 0).await?, numbered(1..=kept + 1), "{line}");
        assert!(kept == 3 || !matches!(answer, Some(Ok(()))), "{line} kept {kept} events after {answer:?}");
        Ok(())
    })
    .await
    .map(drop)
}

#[tokio::test]
async fn an_acknowledged_event_follows_a_move() -> Result<(), StateFailure> {
    for polls in 0.. {
        let [from, to] = [Memory::default(), Memory::default()].map(over);
        let claim = claimed(&from).await?;
        let mut appender = attempt(&claim).await?;
        let moving = async {
            from.take_over(&Scope::everything()).await?;
            from.transfer::<String, Run>(&to, &holder("bob")).await
        };
        let (appended, moved, is_acknowledged_first) = overtaken(polls, appender.append(&[1]), moving).await;
        moved?;
        let kept = events(&to, 0).await?;
        assert!(appended.is_err() || kept == numbered(1..=1), "{appended:?} kept {kept:?} after {polls} polls");
        if is_acknowledged_first {
            break;
        }
    }
    Ok(())
}

#[tokio::test]
async fn a_lost_event_is_reported() -> Result<(), StateFailure> {
    let environment = over(Memory::default());
    let claim = claimed(&environment).await?;
    let mut appender = attempt(&claim).await?;
    for event in 1..=3 {
        appender.append(&[event]).await?;
    }
    let current = claim.state().get(&run()).cloned().unwrap_or_default();
    let closed = claim.close(current.progress).await?;
    let entries = environment.store.list(&environment.root.clone().join("attachments")).await?;
    for lost in entries.iter().filter(|entry| entry.filename().is_some_and(|name| ["1", "2", "3"].contains(&name))) {
        let stored = environment.store.read(lost).await?.map_or_default(|entry| entry.bytes);
        environment.store.remove(lost).await?;
        assert_matches!(environment.events(&closed, 0).try_collect::<Vec<_>>().await, Err(StateFailure::Altered { .. }), "without {lost}");
        environment.store.write(lost, None, stored).await?;
    }
    claim.release().await
}

// --- [BLOBS]

#[tokio::test]
async fn a_claim_keeps_the_blobs_it_names() -> Result<(), StateFailure> {
    let environment = over(Memory::default());
    let claim = claimed(&environment).await?;
    let mut appender = attempt(&claim).await?;
    appender.append(&[1]).await?;
    let (source, repeated, unused) = (claim.save(ARCHIVE.to_vec()).await?, claim.save(ARCHIVE.to_vec()).await?, claim.save(b"unused".to_vec()).await?);
    assert_eq!(source, repeated, "equal contents are stored once");
    let part = environment.claim::<String, Run>(Scope::default(), &holder("bob")).await?;
    assert_matches!(part.retain(&BTreeSet::new()).await, Err(StateFailure::Conflict { .. }), "another writer could be recording a blob");
    part.release().await?;
    claim.retain(&BTreeSet::from([source.clone()])).await?;
    assert_eq!(environment.open(&source).await?, ARCHIVE);
    assert_matches!(environment.open(&unused).await, Err(StateFailure::Altered { .. }));
    assert_eq!(events(&environment, 0).await?, numbered(1..=1), "events stay");
    claim.release().await
}

#[tokio::test]
async fn a_late_removal_leaves_the_blobs_of_the_next_claim() -> Result<(), StateFailure> {
    for resets in [true, false] {
        for polls in 0.. {
            let environment = over(Memory::default());
            let claim = claimed(&environment).await?;
            claim.save(ARCHIVE.to_vec()).await?;
            let removing = async { if resets { claim.reset().await } else { claim.retain(&BTreeSet::new()).await } };
            let saving = async {
                environment.take_over(&Scope::everything()).await?;
                let next = claimed(&environment).await?;
                let blob = next.save(ARCHIVE.to_vec()).await?;
                next.release().await.map(|()| blob)
            };
            let (_, blob, is_removed_first) = overtaken(polls, removing, saving).await;
            assert_eq!(environment.open(&blob?).await.ok().as_deref(), Some(ARCHIVE), "after {polls} polls, resets: {resets}");
            if is_removed_first {
                break;
            }
        }
    }
    Ok(())
}

// --- [READERS_AND_MOVES]

#[rstest]
#[tokio::test(start_paused = true)]
async fn blobs_and_events_follow_their_state(#[values(Fault::Unanswered, Fault::KilledBefore, Fault::KilledAfter)] fault: Fault) -> Result<(), Box<dyn core::error::Error>> {
    let (ann, bob) = (key()?, key()?);
    sweep(fault, 1, async |line| {
        let [origin, destination] = [Memory::default(), Memory::default()];
        let from = sealed(&origin, &ann);
        let claim = claimed(&from).await?;
        let mut appender = attempt(&claim).await?;
        appender.append(&[1, 2]).await?;
        let source = Some(claim.save(ARCHIVE.to_vec()).await?);
        let current = claim.state().get(&run()).cloned().unwrap_or_default();
        claim.set(run(), Some(Run { source, ..current })).await?;
        claim.release().await?;

        from.share::<String, Run>(&(ann.readers() | bob.readers()), &holder("ann")).await?;
        let to = sealed(&destination, &bob);
        drop(line.until_killed(sealed(&origin.behind(line), &bob).transfer::<String, Run>(&sealed(&destination.behind(line), &bob), &holder("bob"))).await);
        sleep(from.lease * 2).await;
        sealed(&origin, &bob).transfer::<String, Run>(&to, &holder("bob")).await?;

        let moved = recorded(&to).await?;
        let blob = moved.source.ok_or_else(|| StateFailure::conflict(&to, "lost its blob"))?;
        assert_eq!(to.open(&blob).await?, ARCHIVE, "{line}");
        let next = claimed(&to).await?;
        attempt(&next).await?.append(&[3]).await?;
        next.release().await?;
        assert_eq!(events(&to, 0).await?, numbered(1..=3), "{line}");
        assert_eq!(crate::object_count(&from).await?, 1, "{line} the head that names the destination");
        Ok::<_, StateFailure>(())
    })
    .await?;
    Ok(())
}
