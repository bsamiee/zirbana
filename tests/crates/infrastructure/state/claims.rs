use core::assert_matches;
use core::cell::{Cell, RefCell};
use core::error::Error;
use core::future::pending;
use core::pin::{Pin, pin};
use core::time::Duration;
use std::collections::{BTreeMap, BTreeSet};
use std::sync::{Arc, mpsc};

use futures::future::{FutureExt, poll_immediate};
use futures::{Stream, StreamExt, TryStreamExt, stream};
use proptest::prelude::ProptestConfig;
use proptest::property_test;
use rstest::rstest;
use tempfile::TempDir;
use tokio::runtime::Builder;
use tokio::task::spawn_blocking;
use tokio::time::{Instant, sleep, timeout};
use zirbana_faults::{Failpoint, Fault, SweepError, block_on_paused, interleave, sweep};
use zirbana_state::{Claim, Files, Partition, Scope, StateFailure, Store, Unreleased};
use zirbana_state_tests::{Memory, holder, over};

use crate::model::{End, Rivals};
use crate::{begun, keeps_head_and_checkpoint, key, object_count, replaceable, values};

// --- [VALUES] --------------------------------------------------------------------------

const ENDS: &[End] = &[End::Release, End::SleepBeforeRelease, End::Crash, End::TakeOver];

// --- [OPERATIONS] ----------------------------------------------------------------------

async fn claimed(environment: &Partition, user: &str) -> Result<Claim<String, u8>, StateFailure> { environment.claim(Scope::everything(), &holder(user)).await }

async fn write<const COUNT: usize>(claim: &Claim<String, u8>, addresses: [&str; COUNT], value: u8) -> Result<(), StateFailure> {
    claim.update(|state| addresses.into_iter().for_each(|address| state.set(address.to_owned(), Some(value)))).await
}

async fn changed<T>(changes: &mut Pin<&mut impl Stream<Item = Result<T, StateFailure>>>) -> Result<bool, StateFailure> {
    timeout(Duration::from_mins(5), changes.next()).await.ok().flatten().transpose().map(|change| change.is_some())
}

async fn repeated<T>(point: &Failpoint, work: impl AsyncFn() -> Result<T, StateFailure>) -> Result<T, StateFailure> {
    match point.run(work()).await {
        Some(Ok(output)) => Ok(output),
        Some(Err(_)) | None => work().await,
    }
}

fn unless_displaced<T>(answer: Result<T, StateFailure>) -> Result<Option<T>, StateFailure> {
    match answer {
        Err(StateFailure::Held { .. } | StateFailure::Ended { .. }) => Ok(None),
        answered => answered.map(Some),
    }
}

// --- [TESTS] ---------------------------------------------------------------------------

// --- [EXCLUSIVITY]

#[property_test]
fn a_second_program_waits_for_what_the_first_uses_and_finds_what_it_left(#[strategy = Rivals::ending(ENDS)] rivals: Rivals) { block_on_paused(rivals.hold(&over(Memory::default())))??; }

#[property_test(config = ProptestConfig::with_cases(32))]
fn a_second_program_on_one_computer_waits_for_the_first_too(#[strategy = Rivals::ending(ENDS)] rivals: Rivals) {
    let folder = TempDir::new()?;
    block_on_paused(rivals.hold(&over(Files::new(folder.path().to_owned()))))??;
}

#[rstest]
#[tokio::test(start_paused = true)]
async fn two_programs_lose_no_confirmed_write_and_leave_no_claim(#[values(Scope::default(), Scope::everything())] displaced: Scope) -> Result<(), Box<dyn Error>> {
    let interleaving = interleave(async |point| {
        let (memory, web, answers) = (Memory::default(), "web".to_owned(), RefCell::new(BTreeMap::new()));
        let environment = begun(&memory).await?;
        let confirmed = || answers.borrow().iter().filter(|(_, is_confirmed)| **is_confirmed).map(|(entry, _)| *entry).collect::<BTreeSet<(usize, usize)>>();
        let appending = async |writer: usize, point: &Arc<Failpoint>, displaced: &Scope| {
            let (own, scope, user, before) = (over(memory.behind(point)), Scope::write([&web]), holder(writer.to_string()), confirmed());
            let found = own.read::<String, BTreeSet<(usize, usize)>>(&scope).await?;
            assert!(before.is_empty() || found.get(&web).is_some_and(|found| found.is_superset(&before)), "{point} {writer} read {found:?} after {before:?}");
            own.take_over(displaced).await?;
            let Some(claim) = unless_displaced(own.claim::<String, BTreeSet<(usize, usize)>>(scope, &user).await)? else { return Ok(()) };
            for entry in [(writer, 0), (writer, 1)] {
                let appended = claim.state().get(&web).into_iter().flatten().copied().chain([entry]).collect();
                let answer = unless_displaced(claim.set(web.clone(), Some(appended)).await)?;
                answers.borrow_mut().insert(entry, answer.is_some());
            }
            unless_displaced(claim.release().await).map(drop)
        };
        let (first, second) = point.run(appending(0, &point.first, &Scope::default()), appending(1, &point.second, &displaced)).await;
        first.and(second)?;
        let left = environment.inspect::<String, BTreeSet<(usize, usize)>>().await?;
        let stored = left.state.get(&web).cloned().unwrap_or_default();
        assert_eq!(left.claims, Vec::new(), "{point} both ended");
        assert!(stored.is_superset(&confirmed()) && stored.iter().all(|entry| answers.borrow().contains_key(entry)), "{point} left {stored:?} after {answers:?}");
        assert!(!confirmed().is_empty(), "{point} one of them proceeds");
        keeps_head_and_checkpoint(&environment).await
    });
    Ok(interleaving.await?)
}

#[tokio::test(start_paused = true)]
async fn a_slow_takeover_ends_no_claim_that_it_did_not_see() -> Result<(), Box<dyn Error>> {
    let (memory, point) = (Memory::default(), Fault::DelayedRequest.at(1));
    let environment = over(memory.clone());
    let seen = claimed(&environment, "ann").await?;
    let succeeding = async {
        seen.release().await?;
        claimed(&environment, "ann").await
    };
    let (ended, next) = point.preempt(over(memory.behind(&point)).take_over(&Scope::everything()), succeeding).await;
    assert_eq!(ended.transpose()?, Some(Vec::new()), "the claim it saw ended by itself");
    let next = next?;
    write(&next, ["web"], 1).await?;
    Ok(next.release().await?)
}

#[tokio::test(start_paused = true)]
async fn a_wait_that_is_stopped_at_any_moment_leaves_no_claim() -> Result<(), SweepError<StateFailure>> {
    sweep(Fault::DelayedRequest, 1, async |point| {
        let memory = Memory::default();
        let (environment, bob) = (over(memory.clone()), holder("bob"));
        let (rival, patience) = (claimed(&environment, "ann").await?, environment.lease / 100);
        let releasing = async {
            rival.release().await?;
            sleep(patience * 2).await;
            Ok::<_, StateFailure>(())
        };
        let waiting = over(memory.behind(point));
        let (waited, released) = point.preempt(waiting.claim_until::<String, u8>(Scope::everything(), &bob, sleep(patience)), releasing).await;
        released?;
        if let Some(claim) = waited.map(unless_displaced).transpose()?.flatten() {
            claim.release().await?;
        }
        assert_eq!(environment.inspect::<String, u8>().await?.claims, Vec::new(), "{point}");
        Ok(())
    })
    .await
}

// --- [CHANGES]

#[tokio::test]
async fn each_change_appends_only_its_value_and_reads_once() -> Result<(), StateFailure> {
    let (memory, point) = (Memory::default(), Failpoint::off());
    let environment = over(memory.behind(&point));
    let claim = environment.claim::<String, String>(Scope::everything(), &holder("ann")).await?;
    let value = "x".repeat(256);
    let write = async |address: usize| {
        let before = point.calls();
        claim.set(address.to_string(), Some(value.clone())).await.map(|()| point.calls() - before)
    };
    let calls = stream::iter((0..64).chain([0])).then(write).try_collect::<Vec<_>>().await?;
    assert_eq!(calls, [[2; 64].as_slice(), &[1]].concat(), "one write and one read each, and an equal value writes nothing");
    let entries = memory.list(&environment.root.join("claims")).await?;
    assert_eq!(entries.len(), 65, "one entry for each change beside the lease");
    for path in entries {
        let stored = memory.read(&path).await?.map_or(0, |entry| entry.bytes.len());
        assert!(stored < value.len() * 2, "{path} holds {stored} bytes");
    }
    Ok(())
}

#[rstest]
#[tokio::test(start_paused = true)]
async fn a_holder_that_repeats_its_interrupted_calls_loses_and_takes_back_nothing(
    #[values(Fault::LostRequest, Fault::LostReply, Fault::Cancellation)] fault: Fault,
) -> Result<(), SweepError<StateFailure>> {
    sweep(fault, 1, async |point| {
        let memory = Memory::default();
        let [interrupted, environment] = [memory.behind(point), memory].map(over);
        let claiming = async || {
            sleep(interrupted.lease * 2).await;
            claimed(&interrupted, "ann").await
        };
        let deployment = repeated(point, claiming).await?;
        drop(point.run(write(&deployment, ["app/api", "app/web", "machine"], 1)).await);
        repeated(point, async || deployment.narrow(Scope::everything().except(["machine"])).await).await?;
        let replacement = environment.claim::<String, u8>(Scope::write(["machine"]), &holder("bob")).await?;
        assert_eq!(values(&replacement.state().within(&replacement.scope())), BTreeMap::from([("machine", 1)]), "{point} the value given up");
        write(&replacement, ["machine"], 2).await?;
        replacement.release().await?;
        drop(point.run(write(&deployment, ["app/api", "app/web"], 3)).await);
        assert_matches!(repeated(point, async || write(&deployment, ["machine"], 4).await).await, Err(StateFailure::Conflict { .. }), "{point} an address of somebody else");
        let released = unless_displaced(repeated(point, async || deployment.release().await).await)?;
        assert!(released.is_some() || fault == Fault::Cancellation, "{point} a claim that nobody displaced");
        drop(deployment);
        sleep(environment.lease * 2).await;
        assert_eq!(values(&environment.inspect().await?.state), BTreeMap::from([("app/api", 3), ("app/web", 3), ("machine", 2)]), "{point}");
        keeps_head_and_checkpoint(&environment).await
    })
    .await
}

#[tokio::test(start_paused = true)]
async fn a_watcher_of_some_addresses_sleeps_through_changes_elsewhere() -> Result<(), StateFailure> {
    let environment = over(Memory::default());
    let deployment = environment.claim::<String, u8>(Scope::everything().except(["operation"]), &holder("ann")).await?;
    let mut changes = pin!(environment.changes(&Scope::default().reading(["operation"]), Duration::from_secs(5)));
    let mut told = async || Ok::<_, StateFailure>([changed(&mut changes).await?, changed(&mut changes).await?]);
    assert_eq!(told().await?, [true, false], "the version it starts from");
    write(&deployment, ["app"], 1).await?;
    assert_eq!(told().await?, [false, false], "the deployment woke itself");
    let loss = environment.claim::<String, u8>(Scope::write(["operation/machine"]), &holder("bob")).await?;
    assert_eq!(told().await?, [true, false], "somebody else began");
    write(&loss, ["operation/machine"], 1).await?;
    assert_eq!(told().await?, [true, false], "what was written");
    loss.release().await?;
    assert_eq!(told().await?, [true, false], "the value moved into the checkpoint");
    deployment.release().await
}

#[tokio::test]
async fn a_reset_partition_begins_anew_for_any_key() -> Result<(), StateFailure> {
    let memory = Memory::default();
    let [sealed, plain] = [Some(key()?), None].map(|key| Partition { key, ..over(memory.clone()) });
    let claim = claimed(&sealed, "ann").await?;
    write(&claim, ["web"], 1).await?;
    let (blob, former) = (claim.attach(&String::new(), b"archive".to_vec()).await?, sealed.location().await?);
    claim.reset().await?;
    let begun = plain.inspect::<String, u8>().await?;
    assert_eq!((values(&begun.state), begun.claims, begun.readers, object_count(&plain).await?), (BTreeMap::new(), Vec::new(), None, 1), "a head alone");
    assert_ne!(plain.location().await?, former, "plans made before do not fit");
    assert_matches!(sealed.open(&blob).await, Err(StateFailure::Altered { .. }));
    keeps_head_and_checkpoint(&plain).await
}

// --- [LEASES]

#[tokio::test(start_paused = true)]
async fn a_claim_goes_on_over_the_store_that_replaces_a_silent_one_and_without_one_until_its_lease_ends() -> Result<(), StateFailure> {
    let memory = Memory::default();
    let (store, environment) = replaceable(&memory);
    let (lease, margin, silence) = (environment.lease, environment.lease / 4, || Arc::new(memory.behind(&Fault::CrashBefore.at(0))));
    let mut changes = pin!(environment.changes(&Scope::everything(), lease));
    assert!(changed(&mut changes).await?, "the version it starts from");
    let claim = claimed(&environment, "ann").await?;
    let fence = claim.fence::<StateFailure>();
    store.replace(silence());
    sleep(lease / 2).await;
    store.replace(Arc::new(memory.clone()));
    assert_matches!(timeout(lease * 4, claim.expiring(margin)).await, Err(_), "a renewed lease has more left");
    write(&claim, ["web"], 1).await?;
    assert!(changed(&mut changes).await?, "what was written since");

    store.replace(silence());
    let silent = Instant::now();
    assert_eq!(claim.expiring(margin).await, margin);
    fence().await?;
    assert_matches!(claim.ended().await, StateFailure::Ended { .. });
    assert!(silent.elapsed() <= lease, "a claim that nobody renews lasted {:?}", silent.elapsed());
    assert_eq!(claim.expiring(margin).await, Duration::ZERO);
    assert_matches!(fence().await, Err(StateFailure::Ended { .. }), "only a live lease tolerates lost replies");
    Ok(())
}

#[tokio::test(start_paused = true)]
async fn a_holder_and_an_observer_learn_soon_that_a_claim_is_over() -> Result<(), Box<dyn Error>> {
    let folder = TempDir::new()?;
    for (environment, leases) in [(over(Memory::default()), 1), (over(Files::new(folder.path().to_owned())), 0)] {
        let (store, lease, moment, ann) = (&environment.store, environment.lease, environment.lease / 10, holder("ann"));
        let claiming = async || environment.claim::<String, u8>(Scope::write(["web"]).reading(["db"]), &ann).await;
        let abandoned = async |address: &str, within: Duration| timeout(within, environment.abandoned(&Scope::write([address]))).await.ok().transpose();
        let displaced = claiming().await?;
        assert_eq!(abandoned("db", moment).await?, Some(()), "a reader writes nothing to {store}");
        let (observed, held) = tokio::join!(abandoned("web/port", lease * 4), timeout(lease * 4, displaced.ended()));
        assert_matches!((observed?, held), (None, Err(_)), "a live writer renews its lease in {store}");
        environment.take_over(&Scope::everything()).await?;
        assert_matches!(timeout(lease / 2, displaced.while_held(pending::<Result<(), StateFailure>>())).await, Ok(Err(StateFailure::Ended { .. })), "work goes on without its claim in {store}");
        drop(claiming().await?);
        assert_eq!(abandoned("web/port", lease * leases + moment).await?, Some(()), "{store}");
    }
    Ok(())
}

// --- [ENDS]

#[tokio::test(start_paused = true)]
async fn leaving_a_claim_at_any_moment_closes_its_fences_and_keeps_what_it_wrote() -> Result<(), SweepError<StateFailure>> {
    sweep(Fault::DelayedRequest, 1, async |point| {
        let memory = Memory::default();
        let (store, environment) = replaceable(&memory);
        let claim = claimed(&environment, "ann").await?;
        store.replace(Arc::new(memory.behind(point)));
        let (fence, passed) = (claim.fence::<StateFailure>(), Cell::new(0));
        let working = async {
            write(&claim, ["web"], 7).await?;
            for _ in 0..3 {
                fence().await?;
                passed.update(|count| count + 1);
                sleep(environment.lease / 3).await;
            }
            Ok::<_, StateFailure>(())
        };
        let leaving = async {
            assert_matches!(claim.release().now_or_never(), None, "{point} a release that is cancelled halfway");
            assert_matches!([fence().await, claim.require_current().await], [Err(StateFailure::Ended { .. }), Err(StateFailure::Ended { .. })], "{point}");
            passed.get()
        };
        let (worked, before) = point.preempt(working, leaving).await;
        worked.map(unless_displaced).transpose()?;
        assert_eq!(passed.get(), before, "{point} no request passes any more");
        claim.release().await?;
        let next = claimed(&over(memory), "bob").await?;
        assert_eq!(values(&next.state()), BTreeMap::from([("web", 7)]), "{point}");
        next.release().await
    })
    .await
}

#[test]
fn a_dropped_claim_closes_its_fences_also_for_a_request_under_way() -> Result<(), Box<dyn Error>> {
    let runtime = Builder::new_current_thread().enable_all().start_paused(true).max_blocking_threads(1).build()?;
    runtime.block_on(async {
        let folder = TempDir::new()?;
        for (environment, has_locks) in [(over(Memory::default()), false), (over(Files::new(folder.path().to_owned())), true)] {
            let (store, claim) = (&environment.store, claimed(&environment, "ann").await?);
            let (fence, (disk, waiting)) = (claim.fence::<StateFailure>(), mpsc::channel::<()>());
            let busy = spawn_blocking(move || waiting.into_iter().for_each(drop));
            let mut asking = fence();
            assert_matches!(poll_immediate(&mut asking).await, None, "{store} is asked first");
            drop((claim, disk));
            assert_matches!([asking.await, fence().await], [Err(StateFailure::Ended { .. }), Err(StateFailure::Ended { .. })], "{store}");
            busy.await?;
            let started = Instant::now();
            environment.claim_until::<String, u8>(Scope::everything(), &holder("bob"), pending::<()>()).await?.release().await?;
            assert_eq!(started.elapsed() < environment.lease, has_locks, "a file lock ends with its claim, whoever still has a fence, and a lease later");
        }
        Ok::<_, Box<dyn Error>>(())
    })
}

#[tokio::test]
async fn work_during_a_claim_releases_it_and_tells_what_failed() -> Result<(), Box<dyn Error>> {
    const FAILURE: &str = "the script failed";
    let (environment, ann) = (over(Memory::default()), holder("ann"));
    let claiming = async || environment.claim::<String, u8>(Scope::write(["web"]), &ann).await;
    let working = async |claim: Claim<String, u8>, displaced: Scope, answer: Result<(), &'static str>| {
        let working = claim.during(async |claim| {
            write(claim, ["web"], 1).await?;
            environment.take_over(&displaced).await?;
            answer.map_err(Box::<dyn Error>::from)
        });
        working.await.map_err(<dyn Error>::downcast::<Unreleased<Box<dyn Error>>>)
    };
    assert_matches!([working(claiming().await?, Scope::default(), Ok(())).await, working(claiming().await?, Scope::everything(), Ok(())).await], [Ok(()), Ok(())], "work that is done");
    assert_matches!(working(claiming().await?, Scope::default(), Err(FAILURE)).await, Err(Err(failure)) if failure.to_string() == FAILURE);
    assert_matches!(working(claiming().await?, Scope::everything(), Err(FAILURE)).await, Err(Ok(both)) if matches!(both.release, StateFailure::Ended { .. }) && both.failure.to_string() == FAILURE);
    let next = claimed(&environment, "bob").await?;
    assert_eq!(values(&next.state()), BTreeMap::from([("web", 1)]));
    Ok(next.release().await?)
}
