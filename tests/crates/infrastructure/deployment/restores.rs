use core::assert_matches;
use std::collections::{BTreeMap, BTreeSet};

use jiff::{SignedDuration, Timestamp};
use rstest::rstest;
use uuid::Uuid;
use zirbana::literal;
use zirbana::reference::{Address, Segment};
use zirbana_accounts_tests::Outcome;
use zirbana_declarations::{aws, backend, backups, environment};
use zirbana_deployment::DeploymentError;
use zirbana_deployment::continuity::recovery::{Remains, Withdrawal};
use zirbana_deployment::state::record::{Instance, Location, Member};
use zirbana_deployment::state::work::continuity::{CompletedRestore, Data, DataChange, Pause, Restoration, RestoreOutcome, RestoreScope, RestoreSource, RestoreStage, RestoredData, Write};
use zirbana_deployment::state::work::lifecycle::MachineStage;
use zirbana_provisioning::record::Request;
use zirbana_valkey::{Engine, container::Capacity};

use crate::closed;
use crate::environments::{Checkout, lost};
use crate::ownership::{archive, archives};

// --- [VALUES] --------------------------------------------------------------------------

const RESTORE: Uuid = Uuid::from_u128(1);

const CARTS: &str = "carts";

const FILES: &str = "files";

// --- [FIXTURES] ------------------------------------------------------------------------

fn two_machines() -> Outcome<Checkout> {
    let production = environment("production").machines([CARTS, FILES].map(closed)).backup(backups(aws::s3("archives")));
    Checkout::declaring(&backend("tools").environments(production))
}

fn carts_and_files(keep_until: Timestamp) -> Outcome<Restoration> {
    let entry = |data, owner: &str, on, change| {
        Ok::<_, zirbana::errors::InvalidValue>(RestoredData {
            data,
            source: RestoreSource::Archive { archive: archive(owner, on), on: literal!(Id<Machine>, on).into() },
            owners: BTreeSet::from([owner.parse()?]),
            recovery: None,
            change,
            ..
        })
    };
    let carts = DataChange::KeyValue { engine: Engine::Valkey, volume: "carts-data".to_owned(), created: None, current_keys: 2, archived_keys: 1, capacity: Capacity::Sufficient };
    let entries = vec![
        entry(Data::KeyValue(CARTS.parse()?), "app:shop/kv:cart", CARTS, carts)?,
        entry(Data::Volume("volume:files".parse()?), "volume:files", FILES, DataChange::Volume { volume: FILES.to_owned(), created: None })?,
    ];
    Ok(Restoration { id: RESTORE, backend: "tools".parse()?, environment: "production".parse()?, store: archives()?, scope: RestoreScope::Databases, keep_until, entries, .. })
}

fn restore_address() -> Outcome<String> { Ok(Address::from(Segment::Backup).child(Segment::Snapshot(format!("restore-{RESTORE}").parse()?)).to_string()) }

fn exchanging<const WRITTEN: usize>(writes: [Write; WRITTEN]) -> RestoreStage { RestoreStage::Exchanging { pause: Pause::default(), writes: writes.into_iter().enumerate().collect() } }

// --- [TESTS] ---------------------------------------------------------------------------

#[rstest]
#[case::loads_beside_what_serves(RestoreStage::Loading { loaded: BTreeSet::from([0]) }, [RestoreOutcome::Undone; 2])]
#[case::exchanges_the_first(exchanging([Write::Begun]), [RestoreOutcome::Undecided, RestoreOutcome::Undone])]
#[case::exchanged_the_first(exchanging([Write::Completed(None)]), [RestoreOutcome::Restored, RestoreOutcome::Undone])]
#[case::overwrites_the_second(exchanging([Write::Completed(None), Write::Begun]), [RestoreOutcome::Restored, RestoreOutcome::Lost])]
#[tokio::test]
async fn a_preview_of_giving_a_restore_up_says_what_each_stage_leaves_behind(
    #[case] stage: RestoreStage,
    #[case] left: [RestoreOutcome; 2],
    #[values(None, Some(CARTS), Some(FILES))] gone: Option<&str>,
) -> Outcome {
    let checkout = two_machines()?;
    checkout.place(&restore_address()?, Request::open(carts_and_files(checkout.host.started + SignedDuration::from_hours(24))?, stage)).await?;
    let losing = gone.map(|machine| Address::from(&literal!(Id<Machine>, machine)).operation());
    checkout.update(|state| losing.iter().for_each(|machine| state.place(machine, lost(MachineStage::Fencing)))).await?;

    let withdrawal = checkout.operate("backup restore", async |operator| operator.withdrawal(None).await).await?;
    let Withdrawal { id, remains: Remains::Data { outcomes }, .. } = withdrawal else { return Err(format!("no restore of data in {withdrawal:?}").into()) };
    let want = [CARTS, FILES].into_iter().zip(left).map(|(on, outcome)| if gone == Some(on) && outcome != RestoreOutcome::Lost { RestoreOutcome::Unreached } else { outcome });
    let outcomes = outcomes.into_iter().map(|entry| entry.outcome).collect::<Vec<_>>();
    assert_eq!((id, outcomes), (RESTORE, want.collect()), "files that were half written stay lost, whether their machine returns or not");
    Ok(())
}

#[tokio::test]
async fn former_data_stays_where_it_is_once_its_server_serves_from_another_machine() -> Outcome {
    let checkout = two_machines()?;
    let outcomes = BTreeMap::from([(0, RestoreOutcome::Restored), (1, RestoreOutcome::Restored)]);
    checkout.place(&restore_address()?, Request::completed(carts_and_files(Timestamp::UNIX_EPOCH)?, CompletedRestore { outcomes, .. })).await?;
    let (server, moved) = (CARTS.parse()?, Instance { members: BTreeMap::from([(Location::Machine(literal!(Id<Machine>, FILES)), Member { .. })]), .. });
    checkout.update(|state| state.services.instances.insert(server, moved)).await?;

    let forgetting = checkout.operate("backup forget", async |operator| operator.former_data(RESTORE).await?.apply(operator).await);
    assert_matches!(forgetting.await, Err(DeploymentError::Destination { name, .. }) if name == CARTS, "the files are still where the restore left their former version");
    Ok(())
}
