use core::assert_matches;
use core::cell::{Cell, RefCell};
use core::error::Error;
use std::collections::{BTreeMap, BTreeSet};
use std::sync::Arc;

use async_trait::async_trait;
use bytes::Bytes;
use futures::FutureExt;
use object_store::path::Path;
use object_store::{Result, UpdateVersion};
use proptest::collection::{btree_map, vec};
use proptest::prelude::{Just, ProptestConfig, Strategy, prop_assert, prop_assert_eq, prop_oneof};
use proptest::property_test;
use proptest::sample::{Index, select};
use rstest::rstest;
use tempfile::TempDir;
use tokio::time::sleep;
use zirbana_faults::{Fault, Line, interleaved, order, paused};
use zirbana_state::store::Stored;
use zirbana_state::{Files, Scope, StateFailure, Store};
use zirbana_state_tests::{Memory, Step, follows, holder, keeps, over};

use crate::Claim;

// --- [VALUES] --------------------------------------------------------------------------

const EXACT: u64 = 1 << f64::MANTISSA_DIGITS;

// --- [TYPES] ---------------------------------------------------------------------------

#[derive(Debug, derive_more::Display)]
#[display("a store without conditions")]
struct Careless {
    held: Memory,
    ignores: fn(Option<&UpdateVersion>) -> bool,
}

#[async_trait]
impl Store for Careless {
    async fn read(&self, key: &Path) -> Result<Option<Stored>> { self.held.read(key).await }

    async fn write(&self, key: &Path, at: Option<&UpdateVersion>, bytes: Bytes) -> Result<Option<UpdateVersion>> {
        let current = self.held.read(key).await?.map(|found| found.version);
        self.held.write(key, if (self.ignores)(at) { current.as_ref() } else { at }, bytes).await
    }

    async fn list(&self, prefix: &Path) -> Result<Vec<Path>> { self.held.list(prefix).await }

    async fn remove(&self, key: &Path) -> Result<()> { self.held.remove(key).await }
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

// --- [TESTS] ---------------------------------------------------------------------------

#[property_test]
fn an_environment_answers_every_sequence_as_a_map_with_one_writer_per_address(#[strategy = steps()] steps: Vec<Step>) {
    paused(async { tokio::spawn(async move { follows(&over(Memory::default()), steps).await }).await })???;
}

#[property_test(config = ProptestConfig::with_cases(32))]
fn local_files_answer_alike_and_end_a_claim_with_its_process(#[strategy = steps()] steps: Vec<Step>) {
    let folder = TempDir::new()?;
    paused(follows(&over(Files::new(folder.path().to_owned())), steps))??;
}

#[property_test]
fn programs_in_any_order_never_hold_one_address_together(#[strategy = order()] order: Vec<Index>, #[strategy = vec(select(vec!["app", "app/web", "app/api", "db"]), 2..4)] scopes: Vec<&'static str>) {
    let (environment, holding) = (over(Memory::default()), RefCell::new(BTreeMap::new()));
    let program = async |(id, address): (usize, &'static str)| {
        let claim: Claim = match environment.claim(Scope::write([address]), &holder(address)).await {
            Err(StateFailure::Held { .. }) => return Ok(None),
            claimed => claimed?,
        };
        let beside = holding.borrow().values().copied().collect::<Vec<&str>>();
        holding.borrow_mut().insert(id, address);
        claim.set(address.to_owned(), Some("x".to_owned())).await?;
        let rival = environment.claim::<String, String>(Scope::write([address]), &holder("eve")).await;
        assert_matches!(rival, Err(StateFailure::Held { .. }), "{address} is held");
        holding.borrow_mut().remove(&id);
        claim.release().await?;
        Ok::<_, StateFailure>(Some((address, beside)))
    };
    let ended = paused(async {
        interleaved(&order, scopes.iter().copied().enumerate().map(|named| program(named).boxed_local())).await.into_iter().collect::<Result<Vec<_>, _>>()
    })??;
    prop_assert!(ended.iter().any(Option::is_some), "one of {:?} proceeds", scopes);
    let met = |(address, beside): &(&str, Vec<&str>)| beside.iter().any(|held| held.starts_with(address) || address.starts_with(held));
    prop_assert!(!ended.iter().flatten().any(met), "{:?}", ended);
}

#[property_test]
fn a_takeover_at_any_moment_keeps_every_acknowledged_write_and_admits_no_later_one(#[strategy = order()] order: Vec<Index>) {
    let (told, found, kept) = paused(async {
        let (environment, told) = (over(Memory::default()), Cell::new(0));
        let lost = environment.claim::<String, u8>(Scope::write(["web"]), &holder("ann")).await?;
        let writing = async {
            for step in 1..=3 {
                match lost.set("web".to_owned(), Some(step)).await {
                    Err(StateFailure::Ended { .. }) => break,
                    written => written?,
                }
                told.set(step);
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
        Ok::<_, StateFailure>((told.get(), found.into_iter().flatten().next(), kept))
    })??;
    prop_assert_eq!(kept, found, "nothing lands after the next holder read");
    prop_assert!((told..=told + 1).contains(&kept.unwrap_or(0)), "{} acknowledged, {:?} kept", told, kept);
}

#[property_test]
fn a_plan_runs_while_its_addresses_hold_what_it_saw_or_what_it_wrote(
    #[strategy = btree_map(select(vec!["app/api", "app/web", "db"]), EXACT..EXACT + 3, 0..4)] planned: BTreeMap<&'static str, u64>,
    #[strategy = btree_map(select(vec!["app/api", "app/web", "db"]), EXACT..EXACT + 3, 0..4)] now: BTreeMap<&'static str, u64>,
) {
    let within = |state: &BTreeMap<&'static str, u64>| state.iter().filter(|(address, _)| address.starts_with("app/")).map(|(address, value)| (*address, *value)).collect::<BTreeMap<_, _>>();
    let answer = paused(async {
        let environment = over(Memory::default());
        let setup = environment.claim::<String, u64>(Scope::everything(), &holder("ann")).await?;
        for (address, value) in &planned {
            setup.set((*address).to_owned(), Some(*value)).await?;
        }
        let basis = setup.state().within(&Scope::write(["app"])).basis()?;
        for address in ["app/api", "app/web", "db"] {
            setup.set(address.to_owned(), now.get(address).copied()).await?;
        }
        setup.release().await?;
        let claim = environment.claim::<String, u64>(Scope::write(["app"]), &holder("bob")).await?;
        Ok::<_, StateFailure>(claim.require_basis(&basis, |_, value| *value == EXACT + 2).await)
    })??;
    let (planned, now) = (within(&planned), within(&now));
    let changed = planned.keys().chain(now.keys()).filter(|address| planned.get(*address) != now.get(*address) && now.get(*address) != Some(&(EXACT + 2))).copied().collect::<BTreeSet<_>>();
    let named = match answer {
        Err(StateFailure::Changed { address, .. }) => Some(address),
        other => other.map(|()| None)?,
    };
    prop_assert_eq!(named.is_none(), changed.is_empty(), "changed {:?}", changed);
    prop_assert!(named.is_none_or(|address| changed.contains(address.as_str())), "named beside {:?}", changed);
}

#[tokio::test]
async fn local_files_meet_what_an_environment_asks_of_a_store() -> Result<(), Box<dyn Error + Send + Sync>> {
    let folder = TempDir::new()?;
    Ok(keeps(&over(Files::new(folder.path().to_owned()))).await?)
}

#[rstest]
#[case::creation(|at: Option<&UpdateVersion>| at.is_none())]
#[case::replacement(|at: Option<&UpdateVersion>| at.is_some())]
#[tokio::test]
async fn a_store_that_ignores_a_condition_holds_no_claim(#[case] ignores: fn(Option<&UpdateVersion>) -> bool) {
    let refused = over(Careless { held: Memory::default(), ignores }).claim::<String, String>(Scope::everything(), &holder("ann")).await;
    assert_matches!(refused, Err(StateFailure::Unconditional { .. }));
}

#[tokio::test]
async fn a_change_costs_its_own_size_and_one_read_whatever_stands() -> Result<(), StateFailure> {
    let (memory, line) = (Memory::default(), Arc::new(Line::intact()));
    let claim: Claim = over(memory.behind(&line)).claim(Scope::everything(), &holder("ann")).await?;
    let mut calls = Vec::new();
    for address in (0..64).chain([0]) {
        let before = line.met();
        claim.set(address.to_string(), Some("x".repeat(256))).await?;
        calls.push(line.met() - before);
    }
    assert_eq!(calls, [[2; 64].as_slice(), &[1]].concat(), "one write and one read each, and an equal value writes nothing");
    let mut largest = 0;
    for entry in memory.list(&Path::from("shop/production/claims")).await? {
        largest = largest.max(memory.read(&entry).await?.map_or(0, |stored| stored.bytes.len()));
    }
    assert!((256..512).contains(&largest), "the largest entry holds {largest} bytes");
    Ok(())
}

#[test]
fn a_claim_whose_store_stops_answering_passes_its_fence_until_its_lease_is_over() -> Result<(), Box<dyn Error>> {
    let answers = paused(async {
        let opening = Arc::new(Line::intact());
        drop(over(Memory::default().behind(&opening)).claim::<String, String>(Scope::everything(), &holder("ann")).await?);
        let environment = over(Memory::default().behind(&Arc::new(Line::new(Fault::KilledBefore, opening.met()))));
        let fence = environment.claim::<String, String>(Scope::everything(), &holder("ann")).await?.fence();
        let young = fence().await;
        sleep(environment.lease).await;
        Ok::<_, StateFailure>((young, fence().await))
    })??;
    assert_matches!(answers, (Ok(()), Err(StateFailure::Ended { .. })));
    Ok(())
}
