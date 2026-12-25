use core::cell::Cell;
use std::collections::BTreeSet;

use rstest::rstest;
use tokio::time::sleep;
use zirbana_faults::{Broken, Fault, sweep};
use zirbana_state::{Environment, Scope, StateFailure};
use zirbana_state_tests::{Memory, holder, over};

use crate::{Claim, LEASE, objects};

// --- [FIXTURES] ------------------------------------------------------------------------

async fn record(claim: &Claim, step: u32) -> Result<(), StateFailure> {
    claim.update(|draft| ["api", "web"].into_iter().try_for_each(|app| draft.set(format!("{app}/{step}"), Some("ready".to_owned())))).await
}

async fn recorded(environment: &Environment) -> Result<BTreeSet<u32>, StateFailure> {
    sleep(LEASE * 2).await;
    let claim: Claim = environment.claim(Scope::everything(), &holder("eve")).await?;
    let state = claim.state();
    let [api, web] = ["api/", "web/"].map(|app| state.iter().filter_map(|(address, _)| address.strip_prefix(app)?.parse().ok()).collect::<BTreeSet<_>>());
    assert_eq!(api, web, "one change lands whole or not at all");
    record(&claim, 0).await?;
    claim.release().await?;
    assert_eq!(objects(environment).await?, 2, "a head and one checkpoint remain when nobody works");
    Ok(api)
}

// --- [TESTS] ---------------------------------------------------------------------------

#[rstest]
#[tokio::test(start_paused = true)]
async fn a_fault_at_any_effect_of_a_change_is_made_good_by_the_next_call(
    #[values(Fault::Unsent, Fault::Unanswered, Fault::DroppedBefore, Fault::DroppedAfter)] fault: Fault,
) -> Result<(), Broken<StateFailure>> {
    sweep(fault, 1, async |line| {
        let memory = Memory::default();
        let environment = over(memory.behind(line));
        let claiming = async || {
            sleep(LEASE * 2).await;
            environment.claim(Scope::everything(), &holder("ann")).await
        };
        let claim: Claim = line.repeated(claiming).await?;
        for step in 1..=3 {
            drop(line.once(record(&claim, step)).await);
        }
        match line.repeated(async || claim.release().await).await {
            Err(StateFailure::Ended { .. }) if matches!(fault, Fault::DroppedBefore | Fault::DroppedAfter) => Ok(()),
            released => released,
        }?;
        drop(claim);
        assert_eq!(recorded(&over(memory)).await?, BTreeSet::from([1, 2, 3]), "{line}");
        Ok(())
    })
    .await
    .map(drop)
}

#[rstest]
#[tokio::test(start_paused = true)]
async fn the_next_program_finds_every_acknowledged_write_of_one_killed_at_any_effect(#[values(Fault::KilledBefore, Fault::KilledAfter)] fault: Fault) -> Result<(), Broken<StateFailure>> {
    sweep(fault, 1, async |line| {
        let (memory, told) = (Memory::default(), Cell::new(0));
        let environment = over(memory.behind(line));
        let program = async {
            let claim: Claim = environment.claim(Scope::everything(), &holder("ann")).await?;
            for step in 1..=3 {
                record(&claim, step).await?;
                told.set(step);
            }
            claim.release().await
        };
        line.until_killed(program).await.transpose()?;
        let found = recorded(&over(memory)).await?;
        assert!([told.get(), told.get() + 1].map(|last| (1..=last).collect()).contains(&found), "{line}: {} acknowledged, {found:?} kept", told.get());
        Ok(())
    })
    .await
    .map(drop)
}
