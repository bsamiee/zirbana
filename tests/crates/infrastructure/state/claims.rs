use core::assert_matches;
use core::cell::{Cell, RefCell};
use core::error::Error;
use core::{future::pending, pin::pin};
use std::collections::{BTreeMap, BTreeSet};
use std::sync::Arc;

use async_trait::async_trait;
use bytes::Bytes;
use futures::{FutureExt, StreamExt, TryStreamExt, stream};
use object_store::{Result, UpdateVersion, path::Path};
use proptest::collection::{btree_map, vec};
use proptest::prelude::{Just, ProptestConfig, Strategy, prop_assert, prop_assert_eq, prop_oneof};
use proptest::property_test;
use proptest::sample::{Index, select};
use rstest::rstest;
use tempfile::{NamedTempFile, TempDir};
use tokio::time::{Instant, advance, sleep};
use zirbana_faults::{Broken, Fault, Line, abandoned, interleaved, order, paused, sweep};
use zirbana_state::{
    Claim, Environment, Files, Scope, StateFailure, Store,
    store::{Stored, write_confirmed},
};
use zirbana_state_tests::{Memory, Step, follows, holder, keeps, over};

use crate::object_count;

// --- [VALUES] --------------------------------------------------------------------------

const PRECISION_LIMIT: u64 = 1 << f64::MANTISSA_DIGITS;
const PLAN_ADDRESSES: [&str; 3] = ["app/api", "app/web", "db"];

// --- [TYPES] ---------------------------------------------------------------------------

#[derive(Debug, derive_more::Display)]
#[display("a store without conditions")]
struct UnconditionalStore {
    memory: Memory,
    ignores: fn(Option<&UpdateVersion>) -> bool,
}

#[async_trait]
impl Store for UnconditionalStore {
    async fn read(&self, key: &Path) -> Result<Option<Stored>> { self.memory.read(key).await }

    async fn write(&self, key: &Path, at: Option<&UpdateVersion>, bytes: Bytes) -> Result<Option<UpdateVersion>> {
        let current = self.memory.read(key).await?.map(|found| found.version);
        self.memory.write(key, if (self.ignores)(at) { current.as_ref() } else { at }, bytes).await
    }

    async fn list(&self, prefix: &Path) -> Result<Vec<Path>> { self.memory.list(prefix).await }

    async fn remove(&self, key: &Path) -> Result<()> { self.memory.remove(key).await }
}

// --- [FIXTURES] ------------------------------------------------------------------------

fn steps() -> impl Strategy<Value = Vec<Step>> {
    let (by, at) = (0_usize..3, select(vec!["", "app", "app/web", "app/website", "db"]));
    let changes = vec((at.clone(), proptest::option::weighted(0.8, 0_u8..3)), 1..3);
    let step = prop_oneof![
        4 => (by.clone(), at.clone(), proptest::option::of(at.clone())).prop_map(|(by, write, read)| Step::Claim { by, write, read }),
        6 => (by.clone(), changes).prop_map(|(by, changes)| Step::Write { by, changes }),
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

async fn interrupted_after_claim(fault: Fault) -> Result<(Environment, Arc<Line>), StateFailure> {
    let opening = Arc::new(Line::intact());
    drop(over(Memory::default().behind(&opening)).claim::<String, u8>(Scope::everything(), &holder("ann")).await?);
    let line = Arc::new(Line::new(fault, opening.met()));
    Ok((over(Memory::default().behind(&line)), line))
}

// --- [TESTS] ---------------------------------------------------------------------------

// --- [EXCLUSIVITY]

#[property_test]
fn in_memory_claims_follow_the_single_writer_model(#[strategy = steps()] steps: Vec<Step>) { paused(follows(&over(Memory::default()), steps))??; }

#[property_test(config = ProptestConfig::with_cases(32))]
fn file_claims_follow_the_model_and_end_with_the_process(#[strategy = steps()] steps: Vec<Step>) {
    let folder = TempDir::new()?;
    paused(follows(&over(Files::new(folder.path().to_owned())), steps))??;
}

#[property_test]
fn concurrent_writers_never_hold_overlapping_addresses(#[strategy = order()] order: Vec<Index>, #[strategy = vec(select(vec!["app", "app/web", "app/api", "db"]), 2..4)] scopes: Vec<&'static str>) {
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
    let results = paused(async { interleaved(&order, scopes.iter().copied().enumerate().map(|named| program(named).boxed_local())).await.into_iter().collect::<Result<Vec<_>, _>>() })??;
    prop_assert!(results.iter().any(Option::is_some), "one of {:?} proceeds", scopes);
    let overlaps = |(address, concurrent): &(&str, Vec<&str>)| concurrent.iter().any(|held| held.starts_with(address) || address.starts_with(held));
    prop_assert!(!results.iter().flatten().any(overlaps), "{:?}", results);
}

#[property_test]
fn takeover_preserves_acknowledged_writes_and_fences_the_previous_writer(#[strategy = order()] order: Vec<Index>) {
    let (acknowledged, found, kept) = paused(async {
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
        let found = interleaved(&order, [writing.boxed_local(), taking.boxed_local()]).await.into_iter().collect::<Result<Vec<_>, StateFailure>>()?;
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
        let (bob, stop) = (holder("bob"), abandoned(polls, pending::<()>()));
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
async fn a_delayed_takeover_cannot_end_a_successor_claim() -> Result<(), StateFailure> {
    let (memory, scope) = (Memory::default(), Scope::everything());
    let line = Arc::new(Line::new(Fault::Held, 1));
    let (unlocker, store) = (over(memory.behind(&line)), over(memory));
    let worker = holder("ann");
    let previous = store.claim::<String, u8>(scope.clone(), &worker).await?;
    let mut takeover = pin!(unlocker.take_over(&scope));
    assert_matches!(line.until_killed(takeover.as_mut()).await, None, "takeover must pause after reading the current holder");
    previous.release().await?;
    let next = store.claim::<String, u8>(scope.clone(), &worker).await?;
    line.release();
    assert_eq!(takeover.await?, [], "the original claim ended independently");
    next.set("web".to_owned(), Some(1)).await?;
    next.release().await
}

#[property_test]
fn plan_basis_accepts_unchanged_values_and_prior_writes_within_scope(
    #[strategy = proptest::array::uniform2(btree_map(select(&PLAN_ADDRESSES[..]), PRECISION_LIMIT..PRECISION_LIMIT + 3, 0..=PLAN_ADDRESSES.len()))] states: [BTreeMap<&'static str, u64>; 2],
) {
    let [planned, now] = states;
    let answer = paused(async {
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
async fn a_lost_write_over_a_removed_record_is_reported() -> Result<()> {
    let (memory, key) = (Memory::default(), Path::from("record"));
    let version = memory.write(&key, None, "one".into()).await?;
    memory.remove(&key).await?;
    let store = memory.behind(&Arc::new(Line::new(Fault::Unsent, 0)));
    let answer = write_confirmed(&store, &key, version.as_ref(), &"two".into()).await;
    assert_matches!(answer, Err(object_store::Error::Generic { .. }), "nobody knows whether another writer refused it");
    Ok(())
}

#[rstest]
#[case::creation(|at: Option<&UpdateVersion>| at.is_none())]
#[case::replacement(|at: Option<&UpdateVersion>| at.is_some())]
#[tokio::test]
async fn claims_require_conditional_creation_and_replacement(#[case] ignores: fn(Option<&UpdateVersion>) -> bool) {
    let refused = over(UnconditionalStore { memory: Memory::default(), ignores }).claim::<String, String>(Scope::everything(), &holder("ann")).await;
    assert_matches!(refused, Err(StateFailure::Unconditional { .. }));
}

#[tokio::test]
async fn each_change_appends_only_its_value_and_reads_once() -> Result<(), StateFailure> {
    let (memory, line) = (Memory::default(), Arc::new(Line::intact()));
    let environment = over(memory.behind(&line));
    let claim = environment.claim::<String, String>(Scope::everything(), &holder("ann")).await?;
    let value = "x".repeat(256);
    let write = async |address: usize| {
        let before = line.met();
        claim.set(address.to_string(), Some(value.clone())).await.map(|()| line.met() - before)
    };
    let calls = stream::iter((0..64).chain([0])).then(write).try_collect::<Vec<_>>().await?;
    assert_eq!(calls, [[2; 64].as_slice(), &[1]].concat(), "one write and one read each, and an equal value writes nothing");
    let sizes = stream::iter(memory.list(&environment.root.join("claims")).await?).then(async |path| memory.read(&path).await.map(|stored| stored.map_or(0, |entry| entry.bytes.len())));
    let largest = sizes.try_fold(0_usize, async |largest, size| Ok(largest.max(size))).await?;
    assert!((value.len()..value.len() * 2).contains(&largest), "the largest entry holds {largest} bytes");
    Ok(())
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
async fn a_dropped_claim_revokes_outstanding_fences() -> Result<(), StateFailure> {
    let (environment, line) = interrupted_after_claim(Fault::Held).await?;
    let shared = environment.claim::<String, u8>(Scope::everything(), &holder("ann")).await?;
    let fence = shared.fence();
    let mut pending = fence();
    assert_matches!(line.until_killed(pending.as_mut()).await, None, "the head read must be in flight");
    drop(shared);
    line.release();
    assert_matches!(pending.await, Err(StateFailure::Ended { .. }), "the outstanding read cannot authorize a request");
    assert_matches!(fence().await, Err(StateFailure::Ended { .. }), "the lease is still visible to other workers");
    Ok(())
}

#[tokio::test(start_paused = true)]
async fn cancelling_release_leaves_the_claim_closed_but_cleanup_retryable() -> Result<(), StateFailure> {
    let (environment, line) = interrupted_after_claim(Fault::Held).await?;
    let claim = environment.claim::<String, u8>(Scope::everything(), &holder("ann")).await?;
    let fence = claim.fence();
    assert_matches!(line.until_killed(claim.release()).await, None, "release must be interrupted before committing");
    assert_matches!(fence().await, Err(StateFailure::Ended { .. }), "a client still holds the old fence");
    assert_matches!(claim.require_current().await, Err(StateFailure::Ended { .. }), "the lease still exists in the store");
    claim.release().await
}

#[tokio::test(start_paused = true)]
async fn release_revokes_fences_while_a_write_holds_the_journal() -> Result<(), StateFailure> {
    let (environment, line) = interrupted_after_claim(Fault::Held).await?;
    let claim = environment.claim::<String, u8>(Scope::everything(), &holder("ann")).await?;
    let fence = claim.fence();
    let (address, submitted) = ("web".to_owned(), Some(7));
    let mut writing = pin!(claim.set(address.clone(), submitted));
    assert_matches!(line.until_killed(writing.as_mut()).await, None, "the write must still own the journal");
    assert_matches!(claim.release().now_or_never(), None, "release must wait for the journal");
    assert_matches!(fence().await, Err(StateFailure::Ended { .. }), "a client cannot start another effect while the journal drains");
    line.release();
    assert_matches!(writing.await, Err(StateFailure::Ended { .. }));
    claim.release().await?;
    assert_eq!(environment.inspect::<String, u8>().await?.state.get(&address).copied(), submitted);
    Ok(())
}

#[tokio::test(start_paused = true)]
async fn an_unreachable_store_allows_fenced_requests_until_lease_expiry() -> Result<(), StateFailure> {
    let (environment, line) = interrupted_after_claim(Fault::KilledBefore).await?;
    let claim = environment.claim::<String, u8>(Scope::everything(), &holder("ann")).await?;
    let fence = claim.fence();
    let mut pending = fence();
    assert_matches!(line.until_killed(pending.as_mut()).await, None, "the store stopped answering before expiry");
    pending.await?;
    advance(environment.lease).await;
    assert_matches!(fence().await, Err(StateFailure::Ended { .. }), "only a live lease tolerates lost replies");
    Ok(())
}

#[rstest]
#[tokio::test(start_paused = true)]
async fn retrying_a_claim_recovers_every_atomic_update(#[values(Fault::Unsent, Fault::Unanswered, Fault::Dropped)] fault: Fault) -> Result<(), Broken<StateFailure>> {
    sweep(fault, 1, async |line| {
        let memory = Memory::default();
        let environment = over(memory.behind(line));
        let claiming = async || {
            sleep(environment.lease * 2).await;
            environment.claim::<String, String>(Scope::everything(), &holder("ann")).await
        };
        let claim = line.repeated(claiming).await?;
        for step in 1..=3 {
            drop(line.once(write_pair(&claim, step)).await);
        }
        match line.repeated(async || claim.release().await).await {
            Err(StateFailure::Ended { .. }) if fault == Fault::Dropped => Ok(()),
            released => released,
        }?;
        drop(claim);
        let recovered = over(memory);
        sleep(recovered.lease * 2).await;
        let next = recovered.claim::<String, String>(Scope::everything(), &holder("eve")).await?;
        let state = next.state();
        let [api, web] = ["api/", "web/"].map(|app| state.iter().filter_map(|(address, _)| address.strip_prefix(app)?.parse::<u32>().ok()).collect::<BTreeSet<_>>());
        assert_eq!(api, web, "{line} atomic updates");
        write_pair(&next, 0).await?;
        next.release().await?;
        assert_eq!(object_count(&recovered).await?, 2, "{line} head and checkpoint after release");
        assert_eq!(api, BTreeSet::from([1, 2, 3]), "{line} recovered steps");
        Ok(())
    })
    .await
    .map(drop)
}
