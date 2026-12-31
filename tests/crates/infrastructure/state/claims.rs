use core::assert_matches;
use core::cell::{Cell, RefCell};
use core::error::Error;
use core::{future::pending, pin::pin, time::Duration};
use std::collections::{BTreeMap, BTreeSet};
use std::sync::Arc;

use futures::{FutureExt, StreamExt, TryStreamExt, stream};
use object_store::{UpdateVersion, path::Path};
use proptest::collection::{btree_map, vec};
use proptest::prelude::{Just, Strategy, prop_assert, prop_assert_eq, prop_oneof};
use proptest::sample::select;
use proptest::{option, property_test};
use rstest::rstest;
use tempfile::{NamedTempFile, TempDir};
use tokio::time::{Instant, advance, sleep, timeout};
use zirbana_faults::{Failpoint, Fault, Pause, Schedule, SweepError, block_on_paused, cancel_after, sweep};
use zirbana_state::{Claim, Files, Partition, Replaceable, Scope, StateFailure, Store, Unreleased, store::write_confirmed};
use zirbana_state_tests::{Memory, holder, over};

use crate::model::{ADDRESSES, Step, follows, keeps};
use crate::{entries, key, object_count};

// --- [VALUES] --------------------------------------------------------------------------

const PRECISION_LIMIT: u64 = 1 << f64::MANTISSA_DIGITS;
const PLAN_ADDRESSES: [&str; 3] = ["app/api", "app/web", "db"];

// --- [FIXTURES] ------------------------------------------------------------------------

fn steps() -> impl Strategy<Value = Vec<Step>> {
    let (by, at) = (0_usize..3, select(&ADDRESSES[..]));
    let changes = vec((at.clone(), option::weighted(0.8, 0_u8..3)), 1..3);
    let step = prop_oneof![
        4 => (by.clone(), at.clone(), option::of(at.clone()), option::of(at.clone())).prop_map(|(by, write, read, except)| Step::Claim { by, write, read, except }),
        6 => (by.clone(), changes).prop_map(|(by, changes)| Step::Write { by, changes }),
        2 => (by.clone(), at.clone()).prop_map(|(by, at)| Step::GiveUp { by, at }),
        2 => by.clone().prop_map(|by| Step::Release { by }),
        1 => by.prop_map(|by| Step::Crash { by }),
        1 => at.prop_map(|at| Step::TakeOver { at }),
        1 => Just(Step::Wait),
    ];
    vec(step, 1..30)
}

async fn write_pair(claim: &Claim<String, String>, step: u32) -> Result<(), StateFailure> {
    claim.update(|draft| ["api", "web"].into_iter().try_for_each(|app| draft.set(format!("{app}/{step}"), Some("ready".to_owned())))).await
}

async fn repeated<T>(point: &Failpoint, work: impl AsyncFn() -> Result<T, StateFailure>) -> Result<T, StateFailure> {
    match point.run(work()).await {
        Some(Ok(output)) => Ok(output),
        Some(Err(_)) | None => work().await,
    }
}

async fn calls_of_a_claim() -> Result<usize, StateFailure> {
    let opening = Failpoint::off();
    drop(over(Memory::default().behind(&opening)).claim::<String, u8>(Scope::everything(), &holder("ann")).await?);
    Ok(opening.calls())
}

async fn paused_after_claim(calls: usize) -> Result<(Partition, Pause), StateFailure> {
    let pause = Pause::before(calls_of_a_claim().await? + calls);
    Ok((over(Memory::default().behind(&pause.point)), pause))
}

// --- [TESTS] ---------------------------------------------------------------------------

// --- [EXCLUSIVITY]

#[property_test]
fn in_memory_claims_follow_the_single_writer_model(#[strategy = steps()] steps: Vec<Step>) { block_on_paused(follows(&over(Memory::default()), steps))??; }

#[property_test]
fn concurrent_writers_never_hold_overlapping_addresses(schedule: Schedule, #[strategy = vec(select(vec!["app", "app/web", "app/api", "db"]), 2..4)] scopes: Vec<&'static str>) {
    let (environment, holding) = (over(Memory::default()), RefCell::new(BTreeMap::new()));
    let program = async |(id, address): (usize, &'static str)| {
        let claim = match environment.claim::<String, String>(Scope::write([address]), &holder(address)).await {
            Err(StateFailure::Held { .. }) => return Ok(None),
            claimed => claimed?,
        };
        let concurrent = holding.borrow().values().copied().collect::<Vec<&str>>();
        holding.borrow_mut().insert(id, address);
        claim.set(address.to_owned(), Some("x".to_owned())).await?;
        let rival = environment.claim::<String, String>(Scope::write([address]), &holder("eve")).await;
        assert_matches!(rival, Err(StateFailure::Held { .. }), "{address} is held");
        holding.borrow_mut().remove(&id);
        claim.release().await?;
        Ok::<_, StateFailure>(Some((address, concurrent)))
    };
    let results = block_on_paused(async { schedule.run(scopes.iter().copied().enumerate().map(|named| program(named).boxed_local())).await.into_iter().collect::<Result<Vec<_>, _>>() })??;
    prop_assert!(results.iter().any(Option::is_some), "one of {:?} proceeds", scopes);
    let overlaps = |(address, concurrent): &(&str, Vec<&str>)| concurrent.iter().any(|held| held.starts_with(address) || address.starts_with(held));
    prop_assert!(!results.iter().flatten().any(overlaps), "{:?}", results);
}

#[property_test]
fn takeover_preserves_acknowledged_writes_and_fences_the_previous_writer(schedule: Schedule) {
    let (acknowledged, found, kept) = block_on_paused(async {
        let (environment, acknowledged) = (over(Memory::default()), Cell::new(0));
        let previous = environment.claim::<String, u8>(Scope::write(["web"]), &holder("ann")).await?;
        let writing = async {
            for step in 1..=3 {
                match previous.set("web".to_owned(), Some(step)).await {
                    Err(StateFailure::Ended { .. }) => break,
                    written => written?,
                }
                acknowledged.set(step);
            }
            Ok(None)
        };
        let taking = async {
            environment.take_over(&Scope::everything()).await?;
            let next = environment.claim::<String, u8>(Scope::write(["web"]), &holder("bob")).await?;
            Ok(next.state().get(&"web".to_owned()).copied())
        };
        let found = schedule.run([writing.boxed_local(), taking.boxed_local()]).await.into_iter().collect::<Result<Vec<_>, StateFailure>>()?;
        let kept = environment.inspect::<String, u8>().await?.state.get(&"web".to_owned()).copied();
        Ok::<_, StateFailure>((acknowledged.get(), found.into_iter().flatten().next(), kept))
    })??;
    prop_assert_eq!(kept, found, "state after the next holder read it");
    prop_assert!((acknowledged..=acknowledged + 1).contains(&kept.unwrap_or(0)), "{} acknowledged, {:?} kept", acknowledged, kept);
}

#[tokio::test(start_paused = true)]
async fn a_waiting_claim_follows_its_rival_or_names_it_once_stopped() -> Result<(), StateFailure> {
    let environment = over(Memory::default());
    let rival = environment.claim::<String, u8>(Scope::write(["web"]), &holder("ann")).await?;
    let (bob, patience) = (holder("bob"), environment.lease * 3);
    let started = Instant::now();
    let refused = environment.claim_until::<String, u8>(Scope::everything(), &bob, sleep(patience)).await;
    assert_matches!(refused, Err(StateFailure::Held { holder, .. }) if holder.user == "ann", "a live claim stays");
    assert_eq!(started.elapsed(), patience, "the limit covers the whole wait");

    let releasing = async {
        sleep(patience).await;
        rival.set("web".to_owned(), Some(1)).await?;
        rival.release().await
    };
    let (next, released) = tokio::join!(environment.claim_until::<String, u8>(Scope::everything(), &bob, pending::<()>()), releasing);
    released?;
    let next = next?;
    assert_eq!(next.state().get(&"web".to_owned()), Some(&1), "the last write of the rival");
    drop(next);
    environment.claim_until::<String, u8>(Scope::everything(), &holder("eve"), pending::<()>()).await?.release().await
}

#[tokio::test(start_paused = true)]
async fn a_wait_stopped_at_any_moment_leaves_no_claim() -> Result<(), StateFailure> {
    for polls in 0.. {
        let environment = over(Memory::default());
        let rival = environment.claim::<String, u8>(Scope::everything(), &holder("ann")).await?;
        let (bob, stop) = (holder("bob"), cancel_after(polls, pending::<()>()));
        let releasing = async {
            sleep(environment.lease / 1_000).await;
            rival.release().await
        };
        let (answer, released) = tokio::join!(environment.claim_until::<String, u8>(Scope::everything(), &bob, stop), releasing);
        released?;
        let is_claimed = match answer {
            Ok(claim) => claim.release().await.map(|()| true)?,
            Err(StateFailure::Held { .. }) => false,
            Err(failure) => return Err(failure),
        };
        assert_matches!(&*environment.inspect::<String, u8>().await?.claims, [], "stopped after {polls} polls");
        if is_claimed {
            assert_ne!(polls, 0, "the rival left before the wait began");
            break;
        }
    }
    Ok(())
}

#[tokio::test]
async fn a_delayed_takeover_cannot_end_a_successor_claim() -> Result<(), Box<dyn Error>> {
    let (memory, scope) = (Memory::default(), Scope::everything());
    let ending = Pause::before(1);
    let (unlocker, store) = (over(memory.behind(&ending.point)), over(memory));
    let worker = holder("ann");
    let previous = store.claim::<String, u8>(scope.clone(), &worker).await?;
    let mut takeover = pin!(unlocker.take_over(&scope));
    let ending = ending.during(takeover.as_mut()).await?;
    previous.release().await?;
    let next = store.claim::<String, u8>(scope.clone(), &worker).await?;
    ending.resume();
    assert_eq!(takeover.await?, [], "the original claim ended independently");
    next.set("web".to_owned(), Some(1)).await?;
    Ok(next.release().await?)
}

#[property_test]
fn plan_basis_accepts_unchanged_values_and_prior_writes_within_scope(
    #[strategy = proptest::array::uniform2(btree_map(select(&PLAN_ADDRESSES[..]), PRECISION_LIMIT..PRECISION_LIMIT + 3, 0..=PLAN_ADDRESSES.len()))] states: [BTreeMap<&'static str, u64>; 2],
) {
    let [planned, now] = states;
    let answer = block_on_paused(async {
        let environment = over(Memory::default());
        let setup = environment.claim::<String, u64>(Scope::everything(), &holder("ann")).await?;
        for (address, value) in &planned {
            setup.set((*address).to_owned(), Some(*value)).await?;
        }
        let basis = setup.state().within(&Scope::write(["app"])).basis()?;
        for address in PLAN_ADDRESSES {
            setup.set(address.to_owned(), now.get(address).copied()).await?;
        }
        setup.release().await?;
        let claim = environment.claim::<String, u64>(Scope::write(["app"]), &holder("bob")).await?;
        Ok::<_, StateFailure>(claim.require_basis(&basis, |_, value| *value == PRECISION_LIMIT + 2).await)
    })??;
    let changed = PLAN_ADDRESSES.into_iter().filter(|address| address.starts_with("app/") && planned.get(address) != now.get(address) && now.get(address) != Some(&(PRECISION_LIMIT + 2)));
    let changed = changed.collect::<Vec<_>>();
    let named = match answer {
        Err(StateFailure::Changed { address, .. }) => Some(address),
        other => other.map(|()| None)?,
    };
    prop_assert_eq!(named.is_none(), changed.is_empty(), "changed {:?}", changed);
    prop_assert!(named.is_none_or(|address| changed.contains(&address.as_str())), "changed addresses {:?}", changed);
}

// --- [CONDITIONAL_WRITES]

#[tokio::test]
async fn local_files_support_conditional_writes_and_exclusive_claims() -> Result<(), Box<dyn Error + Send + Sync>> {
    let folder = TempDir::new()?;
    Ok(keeps(&over(Files::new(folder.path().to_owned()))).await?)
}

#[tokio::test]
async fn files_a_crash_left_staged_are_no_records() -> Result<(), Box<dyn Error>> {
    let folder = TempDir::new()?;
    let _staged = NamedTempFile::new_in(folder.path())?;
    assert_matches!(&*Files::new(folder.path().to_owned()).list(&Path::default()).await?, []);
    Ok(())
}

#[tokio::test]
async fn a_lost_write_over_a_removed_record_is_reported() -> object_store::Result<()> {
    let (memory, key) = (Memory::default(), Path::from("record"));
    let version = memory.write(&key, None, "one".into()).await?;
    memory.remove(&key).await?;
    let store = memory.behind(&Fault::LostRequest.at(0));
    let answer = write_confirmed(&store, &key, version.as_ref(), &"two".into()).await;
    assert_matches!(answer, Err(object_store::Error::Generic { .. }), "nobody knows whether another writer refused it");
    Ok(())
}

#[rstest]
#[case::creation(|at: Option<&UpdateVersion>| at.is_none())]
#[case::replacement(|at: Option<&UpdateVersion>| at.is_some())]
#[tokio::test]
async fn state_requires_conditional_creation_and_replacement(#[case] ignores: fn(Option<&UpdateVersion>) -> bool) {
    let environment = over(Memory::default().ignoring(ignores));
    let published = environment.document::<u8>("published").revise(|_| Ok::<_, StateFailure>((1, ()))).await;
    assert_matches!(published, Err(StateFailure::Unconditional { .. }), "a document");
    assert_matches!(environment.claim::<String, String>(Scope::everything(), &holder("ann")).await, Err(StateFailure::Unconditional { .. }), "a claim");
}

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
    let sizes = stream::iter(memory.list(&environment.root.join("claims")).await?).then(async |path| memory.read(&path).await.map(|stored| stored.map_or(0, |entry| entry.bytes.len())));
    let largest = sizes.try_fold(0_usize, async |largest, size| Ok(largest.max(size))).await?;
    assert!((value.len()..value.len() * 2).contains(&largest), "the largest entry holds {largest} bytes");
    Ok(())
}

// --- [ENDS]

#[rstest]
#[tokio::test(start_paused = true)]
async fn repeating_an_interrupted_narrowing_restores_no_earlier_value(#[values(Fault::LostRequest, Fault::LostReply, Fault::Cancellation)] fault: Fault) -> Result<(), SweepError<StateFailure>> {
    sweep(fault, 1, async |point| {
        let memory = Memory::default();
        let (interrupted, store) = (over(memory.behind(point)), over(memory));
        let claiming = async || {
            sleep(interrupted.lease * 2).await;
            interrupted.claim::<String, u8>(Scope::everything(), &holder("ann")).await
        };
        let deployment = repeated(point, claiming).await?;
        repeated(point, async || deployment.set("machine".to_owned(), Some(1)).await).await?;
        repeated(point, async || deployment.narrow(Scope::everything().except(["machine"])).await).await?;
        let replacement = store.claim::<String, u8>(Scope::write(["machine"]), &holder("bob")).await?;
        assert_eq!(replacement.state().get(&"machine".to_owned()), Some(&1), "{point} the value given up");
        replacement.set("machine".to_owned(), Some(2)).await?;
        replacement.release().await?;
        repeated(point, async || deployment.set("app".to_owned(), Some(3)).await).await?;
        assert_eq!(deployment.state().get(&"machine".to_owned()), None, "{point} an address of somebody else");
        assert_matches!(deployment.set("machine".to_owned(), Some(4)).await, Err(StateFailure::Conflict { .. }), "{point}");
        match repeated(point, async || deployment.release().await).await {
            Err(StateFailure::Ended { .. }) if fault != Fault::LostRequest => (),
            released => released?,
        }
        let state = store.inspect::<String, u8>().await?.state;
        assert_eq!(state.iter().map(|(address, value)| (address.as_str(), *value)).collect::<Vec<_>>(), [("app", 3), ("machine", 2)], "{point}");
        Ok(())
    })
    .await
    .map(drop)
}

#[tokio::test(start_paused = true)]
async fn a_narrowing_that_never_reached_the_store_changes_nothing() -> Result<(), StateFailure> {
    let memory = Memory::default();
    let (environment, rival) = (over(memory.behind(&Fault::LostRequest.at(calls_of_a_claim().await?))), over(memory));
    let claim = environment.claim::<String, u8>(Scope::everything(), &holder("ann")).await?;
    assert_matches!(claim.narrow(Scope::write(["app"])).await, Err(StateFailure::Store(_)));
    assert_matches!(rival.claim::<String, u8>(Scope::write(["machine"]), &holder("bob")).await, Err(StateFailure::Held { .. }));
    claim.set("machine".to_owned(), Some(1)).await?;
    claim.release().await
}

#[tokio::test(start_paused = true)]
async fn a_displaced_holder_leaves_nothing_behind_while_its_program_runs() -> Result<(), Box<dyn Error>> {
    let folder = TempDir::new()?;
    for environment in [over(Memory::default()), over(Files::new(folder.path().to_owned()))] {
        let displaced = environment.claim::<String, u8>(Scope::everything(), &holder("ann")).await?;
        displaced.set("web".to_owned(), Some(1)).await?;
        environment.take_over(&Scope::everything()).await?;
        environment.claim::<String, u8>(Scope::everything(), &holder("bob")).await?.release().await?;
        assert_eq!(object_count(&environment).await?, 2, "head and checkpoint in {}", environment.store);
        assert_matches!(displaced.ended().await, StateFailure::Ended { .. });
    }
    Ok(())
}

#[tokio::test]
async fn a_claim_narrows_to_addresses_of_its_own_alone() -> Result<(), StateFailure> {
    let environment = over(Memory::default());
    let claim = environment.claim::<String, u8>(Scope::everything().except(["operation"]), &holder("ann")).await?;
    claim.narrow(Scope::write(["app"]).reading(["db"])).await?;
    for wider in [Scope::everything(), Scope::write(["db"]), Scope::write(["app"]).reading(["operation"])] {
        assert_matches!(claim.narrow(wider.clone()).await, Err(StateFailure::Conflict { .. }), "{wider:?}");
    }
    claim.release().await
}

#[tokio::test(start_paused = true)]
async fn an_observer_learns_that_a_writer_died() -> Result<(), Box<dyn Error>> {
    let folder = TempDir::new()?;
    for (environment, leases) in [(over(Memory::default()), 1), (over(Files::new(folder.path().to_owned())), 0)] {
        let (store, moment) = (&environment.store, environment.lease / 10);
        let claim = environment.claim::<String, u8>(Scope::write(["web"]).reading(["db"]), &holder("ann")).await?;
        let abandoned = async |address: &str, within: Duration| timeout(within, environment.abandoned(&Scope::write([address]))).await.ok().transpose();
        assert_eq!(abandoned("db", moment).await?, Some(()), "a reader writes nothing to {store}");
        assert_eq!(abandoned("web/port", environment.lease * 4).await?, None, "a live writer renews its lease in {store}");
        drop(claim);
        assert_eq!(abandoned("web/port", environment.lease * leases + moment).await?, Some(()), "{store}");
    }
    Ok(())
}

#[tokio::test(start_paused = true)]
async fn a_holder_learns_how_much_of_an_unrenewed_lease_is_left() -> Result<(), StateFailure> {
    let environment = over(Memory::default().behind(&Fault::CrashBefore.at(calls_of_a_claim().await?)));
    let (margin, started) = (environment.lease / 4, Instant::now());
    let lost = environment.claim::<String, u8>(Scope::everything(), &holder("ann")).await?;
    assert_eq!((lost.expiring(margin).await, started.elapsed()), (margin, environment.lease.saturating_sub(margin)));

    let environment = over(Memory::default());
    let renewed = environment.claim::<String, u8>(Scope::everything(), &holder("bob")).await?;
    assert_eq!(timeout(environment.lease * 4, renewed.expiring(margin)).await.ok(), None, "a renewed lease has more left");
    renewed.release().await?;
    assert_eq!(renewed.expiring(margin).await, Duration::ZERO);
    Ok(())
}

#[tokio::test(start_paused = true)]
async fn a_holder_learns_soon_that_another_took_over() -> Result<(), Box<dyn Error>> {
    let folder = TempDir::new()?;
    for environment in [over(Memory::default()), over(Files::new(folder.path().to_owned()))] {
        let claim = environment.claim::<String, u8>(Scope::everything(), &holder("ann")).await?;
        assert_matches!(timeout(environment.lease * 4, claim.ended()).await, Err(_), "nobody took over in {}", environment.store);
        environment.take_over(&Scope::everything()).await?;
        assert_matches!(timeout(environment.lease / 2, claim.ended()).await, Ok(StateFailure::Ended { .. }), "{}", environment.store);
    }
    Ok(())
}

#[rstest]
#[case::done(Ok(()), false)]
#[case::failed(Err("the script failed"), false)]
#[case::done_after_another_took_over(Ok(()), true)]
#[case::failed_after_another_took_over(Err("the script failed"), true)]
#[tokio::test]
async fn work_during_a_claim_releases_it_and_tells_what_failed(#[case] answer: Result<(), &'static str>, #[case] is_displaced: bool) -> Result<(), Box<dyn Error>> {
    let environment = over(Memory::default());
    let claim = environment.claim::<String, u8>(Scope::everything(), &holder("ann")).await?;
    let working = claim.during(async |claim| {
        claim.set("web".to_owned(), Some(1)).await?;
        if is_displaced {
            environment.take_over(&Scope::everything()).await?;
        }
        answer.map_err(Box::<dyn Error>::from)
    });
    let failure = working.await.err();
    let release = failure.as_deref().and_then(|failure| failure.downcast_ref::<Unreleased<Box<dyn Error>>>()).map(|both| &both.release);
    assert_eq!((failure.is_some(), release.is_some()), (answer.is_err(), answer.is_err() && is_displaced), "{failure:?}");
    assert_matches!(release, None | Some(StateFailure::Ended { .. }));
    let next = environment.claim::<String, u8>(Scope::everything(), &holder("bob")).await?;
    assert_eq!(next.state().get(&"web".to_owned()), Some(&1));
    Ok(next.release().await?)
}

#[tokio::test(start_paused = true)]
async fn a_claim_goes_on_over_the_store_that_replaces_its_first_one() -> Result<(), StateFailure> {
    let memory = Memory::default();
    let store = Arc::new(Replaceable::new(Arc::new(memory.behind(&Fault::CrashBefore.at(calls_of_a_claim().await? + 1)))));
    let environment = Partition { store: store.clone(), ..over(memory.clone()) };
    let mut changes = pin!(environment.changes(&Scope::everything(), environment.lease));
    changes.next().await.transpose()?;
    let claim = environment.claim::<String, u8>(Scope::everything(), &holder("ann")).await?;
    sleep(environment.lease / 2).await;
    store.replace(Arc::new(memory));
    sleep(environment.lease * 2).await;
    claim.set("web".to_owned(), Some(1)).await?;
    changes.next().await.transpose()?;
    claim.release().await
}

// --- [RECOVERY]

#[tokio::test]
async fn a_saved_fence_does_not_keep_the_file_lock() -> Result<(), Box<dyn Error>> {
    let folder = TempDir::new()?;
    let files = over(Files::new(folder.path().to_owned()));
    let local = files.claim::<String, u8>(Scope::everything(), &holder("ann")).await?;
    let fence = local.fence();
    drop(local);
    assert_matches!(fence().await, Err(StateFailure::Ended { .. }), "the file lock was dropped");
    files.claim::<String, u8>(Scope::everything(), &holder("bob")).await?.release().await?;
    Ok(())
}

#[tokio::test(start_paused = true)]
async fn a_dropped_claim_revokes_outstanding_fences() -> Result<(), Box<dyn Error>> {
    let (environment, reading) = paused_after_claim(0).await?;
    let shared = environment.claim::<String, u8>(Scope::everything(), &holder("ann")).await?;
    let fence = shared.fence();
    let mut pending = fence();
    let reading = reading.during(pending.as_mut()).await?;
    drop(shared);
    reading.resume();
    assert_matches!(pending.await, Err(StateFailure::Ended { .. }), "the outstanding read cannot authorize a request");
    assert_matches!(fence().await, Err(StateFailure::Ended { .. }), "the lease is still visible to other workers");
    Ok(())
}

#[tokio::test(start_paused = true)]
async fn cancelling_release_leaves_the_claim_closed_but_cleanup_retryable() -> Result<(), Box<dyn Error>> {
    let (environment, committing) = paused_after_claim(0).await?;
    let claim = environment.claim::<String, u8>(Scope::everything(), &holder("ann")).await?;
    let fence = claim.fence();
    let _uncommitted = committing.during(claim.release()).await?;
    assert_matches!(fence().await, Err(StateFailure::Ended { .. }), "a client still holds the old fence");
    assert_matches!(claim.require_current().await, Err(StateFailure::Ended { .. }), "the lease still exists in the store");
    Ok(claim.release().await?)
}

#[tokio::test(start_paused = true)]
async fn a_release_during_the_periodic_look_at_the_head_succeeds() -> Result<(), Box<dyn Error>> {
    let (environment, looking) = paused_after_claim(1).await?;
    let claim = environment.claim::<String, u8>(Scope::everything(), &holder("ann")).await?;
    let looking = looking.during(sleep(environment.lease)).await?;
    let (released, ()) = tokio::join!(claim.release(), async { looking.resume() });
    released?;
    Ok(environment.claim::<String, u8>(Scope::everything(), &holder("bob")).await?.release().await?)
}

#[tokio::test(start_paused = true)]
async fn a_watcher_of_some_addresses_sleeps_through_changes_elsewhere() -> Result<(), StateFailure> {
    let interval = Duration::from_secs(5);
    let environment = over(Memory::default());
    let deployment = environment.claim::<String, u8>(Scope::everything().except(["operation"]), &holder("ann")).await?;
    let mut changes = pin!(environment.changes(&Scope::default().reading(["operation"]), interval));
    let mut has_changed = async || timeout(interval * 4, changes.next()).await.ok().flatten().transpose().map(|change| change.is_some());
    assert!(has_changed().await?, "the version it starts from");
    deployment.set("app".to_owned(), Some(1)).await?;
    assert!(!has_changed().await?, "the deployment woke itself");
    let loss = environment.claim::<String, u8>(Scope::write(["operation/machine"]), &holder("bob")).await?;
    loss.set("operation/machine".to_owned(), Some(1)).await?;
    assert_eq!((has_changed().await?, has_changed().await?), (true, false));
    loss.release().await?;
    assert_eq!((has_changed().await?, has_changed().await?), (true, false), "the value moved into the checkpoint");
    deployment.release().await
}

#[tokio::test]
async fn a_replaced_snapshot_takes_over_all_values_or_none() -> Result<(), StateFailure> {
    let [source, target] = [Memory::default(), Memory::default()].map(over);
    let current = source.claim::<String, String>(Scope::everything(), &holder("ann")).await?;
    current.set("app/web".to_owned(), Some("w2".to_owned())).await?;
    let next = current.state();
    current.release().await?;
    let narrow = target.claim::<String, String>(Scope::write(["db"]), &holder("ann")).await?;
    narrow.set("db".to_owned(), Some("d1".to_owned())).await?;
    let is_refused = narrow.update(|draft| Ok::<_, StateFailure>(matches!(draft.replace(&next), Err(StateFailure::Conflict { .. })))).await?;
    assert_eq!((is_refused, entries(&narrow.state())), (true, vec![("db", "d1")]), "it would write values of others");
    narrow.release().await?;
    let claim = target.claim::<String, String>(Scope::write(["app", "db"]), &holder("ann")).await?;
    claim.update(|draft| draft.replace(&next)).await?;
    claim.release().await?;
    assert_eq!(entries(&target.inspect::<String, String>().await?.state), [("app/web", "w2")]);
    Ok(())
}

#[tokio::test]
async fn a_reset_partition_begins_anew_for_any_key() -> Result<(), StateFailure> {
    let memory = Memory::default();
    let [sealed, plain] = [Some(key()?), None].map(|key| Partition { key, ..over(memory.clone()) });
    let claim = sealed.claim::<String, String>(Scope::everything(), &holder("ann")).await?;
    claim.set("web".to_owned(), Some("w1".to_owned())).await?;
    let blob = claim.attach(&String::new(), b"archive".to_vec()).await?;
    let former = sealed.location().await?;
    claim.reset().await?;
    let begun = plain.inspect::<String, String>().await?;
    assert_eq!((entries(&begun.state), begun.claims, begun.readers, object_count(&plain).await?), (Vec::new(), Vec::new(), None, 1), "a head alone");
    assert_ne!(plain.location().await?, former, "plans made before do not fit");
    assert_matches!(sealed.open(&blob).await, Err(StateFailure::Altered { .. }));
    let next = plain.claim::<String, String>(Scope::everything(), &holder("bob")).await?;
    next.set("web".to_owned(), Some("w2".to_owned())).await?;
    next.release().await
}

#[tokio::test(start_paused = true)]
async fn release_revokes_fences_while_a_write_holds_the_journal() -> Result<(), Box<dyn Error>> {
    let (environment, appending) = paused_after_claim(0).await?;
    let claim = environment.claim::<String, u8>(Scope::everything(), &holder("ann")).await?;
    let fence = claim.fence();
    let (address, submitted) = ("web".to_owned(), Some(7));
    let mut writing = pin!(claim.set(address.clone(), submitted));
    let appending = appending.during(writing.as_mut()).await?;
    assert_matches!(claim.release().now_or_never(), None, "release must wait for the journal");
    assert_matches!(fence().await, Err(StateFailure::Ended { .. }), "a client cannot start another effect while the journal drains");
    appending.resume();
    assert_matches!(writing.await, Err(StateFailure::Ended { .. }));
    claim.release().await?;
    assert_eq!(environment.inspect::<String, u8>().await?.state.get(&address).copied(), submitted);
    Ok(())
}

#[tokio::test(start_paused = true)]
async fn an_unreachable_store_allows_fenced_requests_until_lease_expiry() -> Result<(), StateFailure> {
    let point = Fault::CrashBefore.at(calls_of_a_claim().await?);
    let environment = over(Memory::default().behind(&point));
    let claim = environment.claim::<String, u8>(Scope::everything(), &holder("ann")).await?;
    let fence = claim.fence();
    let mut pending = fence();
    assert_matches!(point.run(pending.as_mut()).await, None, "the store stopped answering before expiry");
    pending.await?;
    advance(environment.lease).await;
    assert_matches!(fence().await, Err(StateFailure::Ended { .. }), "only a live lease tolerates lost replies");
    Ok(())
}

#[rstest]
#[case::lost(|call| Fault::LostRequest.at(call))]
#[case::pending(|call| Pause::before(call).point)]
#[tokio::test(start_paused = true)]
async fn a_claim_outlives_a_renewal_without_an_answer(#[case] inject: fn(usize) -> Arc<Failpoint>) -> Result<(), StateFailure> {
    let point = inject(calls_of_a_claim().await?);
    let environment = over(Memory::default().behind(&point));
    let claim = environment.claim::<String, u8>(Scope::everything(), &holder("ann")).await?;
    sleep(environment.lease * 2).await;
    assert!(point.is_reached(), "a renewal met {point}");
    let rival = environment.claim::<String, u8>(Scope::everything(), &holder("eve")).await;
    assert_matches!(rival, Err(StateFailure::Held { holder, .. }) if holder.user == "ann", "{point}");
    claim.set("web".to_owned(), Some(1)).await?;
    claim.release().await
}

#[rstest]
#[tokio::test(start_paused = true)]
async fn retrying_a_claim_recovers_every_atomic_update(#[values(Fault::LostRequest, Fault::LostReply, Fault::Cancellation)] fault: Fault) -> Result<(), SweepError<StateFailure>> {
    sweep(fault, 1, async |point| {
        let memory = Memory::default();
        let environment = over(memory.behind(point));
        let claiming = async || {
            sleep(environment.lease * 2).await;
            environment.claim::<String, String>(Scope::everything(), &holder("ann")).await
        };
        let claim = repeated(point, claiming).await?;
        for step in 1..=3 {
            drop(point.run(write_pair(&claim, step)).await);
        }
        match repeated(point, async || claim.release().await).await {
            Err(StateFailure::Ended { .. }) if fault == Fault::Cancellation => Ok(()),
            released => released,
        }?;
        drop(claim);
        let recovered = over(memory);
        sleep(recovered.lease * 2).await;
        let next = recovered.claim::<String, String>(Scope::everything(), &holder("eve")).await?;
        let state = next.state();
        let [api, web] = ["api/", "web/"].map(|app| state.iter().filter_map(|(address, _)| address.strip_prefix(app)?.parse::<u32>().ok()).collect::<BTreeSet<_>>());
        assert_eq!(api, web, "{point} atomic updates");
        write_pair(&next, 0).await?;
        next.release().await?;
        assert_eq!(object_count(&recovered).await?, 2, "{point} head and checkpoint after release");
        assert_eq!(api, BTreeSet::from([1, 2, 3]), "{point} recovered steps");
        Ok(())
    })
    .await
    .map(drop)
}
