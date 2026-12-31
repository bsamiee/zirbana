use std::collections::{BTreeMap, BTreeSet};

use jiff::{SignedDuration, Timestamp};
use rstest::rstest;
use uuid::Uuid;
use zirbana::literal;
use zirbana::reference::{Address, Segment};
use zirbana_accounts_tests::Outcome;
use zirbana_declarations::{aws, backend, backups, environment};
use zirbana_deployment::continuity::recovery::{Remains, Withdrawal};
use zirbana_deployment::state::record::{Instance, Location, Member};
use zirbana_deployment::state::work::continuity::{CompletedRestore, Data, DataChange, Pause, Restoration, RestoreOutcome, RestoreScope, RestoreStage, RestoredData, Write};
use zirbana_deployment::state::work::lifecycle::MachineStage;
use zirbana_project_tests::document;
use zirbana_provisioning::record::Request;
use zirbana_valkey::Engine;
use zirbana_valkey::container::{self, Capacity};

use crate::closed;
use crate::environments::{Checkout, is_refused, lost};
use crate::ownership::{archive, archives};

// --- [VALUES] --------------------------------------------------------------------------

const RESTORE: Uuid = Uuid::from_u128(1);

const CARTS: &str = "carts";

const FILES: &str = "files";

const MEDIA: &str = "media";

// --- [FIXTURES] ------------------------------------------------------------------------

fn three_machines() -> Outcome<Checkout> {
    let production = environment("production").machines([CARTS, FILES, MEDIA].map(closed)).backup(backups(aws::s3("archives")));
    Checkout::declaring(&backend("tools").environments(production))
}

fn carts_files_and_media(keep_until: Timestamp) -> Outcome<Restoration> {
    let entry = |data, owner: &str, on, change| {
        Ok::<_, zirbana::errors::InvalidValue>(RestoredData { data, on: literal!(Id<Machine>, on).into(), archive: Some(archive(owner, on)), owners: BTreeSet::from([owner.parse()?]), change, .. })
    };
    let restoration = container::Restoration { id: RESTORE, former: "appendonlydir".to_owned() };
    let carts = DataChange::KeyValue { restoration, engine: Engine::Valkey, volume: "carts-data".to_owned(), created: None, current_keys: 2, archived_keys: 1, capacity: Capacity::Sufficient };
    let entries = vec![
        entry(Data::KeyValue(CARTS.parse()?), "app:shop/kv:cart", CARTS, carts)?,
        entry(Data::Volume("volume:files".parse()?), "volume:files", FILES, DataChange::Volume { volume: FILES.to_owned(), created: None })?,
        entry(Data::Volume("volume:media".parse()?), "volume:media", MEDIA, DataChange::Disk { volume: MEDIA.to_owned(), directory: RESTORE })?,
    ];
    Ok(Restoration { id: RESTORE, backend: "tools".parse()?, environment: "production".parse()?, store: archives()?, scope: RestoreScope::Databases, keep_until, entries, .. })
}

fn restore_address() -> String { Address::from(Segment::Backup).child(Segment::Order(RESTORE)).to_string() }

fn exchanging<const WRITTEN: usize>(writes: [Write; WRITTEN]) -> RestoreStage { RestoreStage::Exchanging { pause: Pause::default(), writes: writes.into_iter().enumerate().collect() } }

fn exchanged() -> CompletedRestore { CompletedRestore { writes: (0..3).map(|entry| (entry, Write::Completed(None))).collect(), .. } }

// --- [TESTS] ---------------------------------------------------------------------------

#[rstest]
#[case::reserves_its_archives(RestoreStage::Reserving, [RestoreOutcome::Undone; 3], false)]
#[case::loads_beside_what_serves(RestoreStage::Loading { loaded: BTreeSet::from([0]) }, [RestoreOutcome::Undone; 3], false)]
#[case::stops_the_programs(RestoreStage::Pausing(Pause::default()), [RestoreOutcome::Undone; 3], true)]
#[case::archives_what_it_replaces(RestoreStage::Sealing(Pause::default()), [RestoreOutcome::Undone; 3], true)]
#[case::ends_before_it_wrote_anything(RestoreStage::Resuming { pause: Pause::default(), writes: BTreeMap::new(), withdrawn: Some("a queue disagrees".to_owned()) }, [RestoreOutcome::Undone; 3], false)]
#[case::exchanges_the_first(exchanging([Write::Begun]), [RestoreOutcome::Undecided, RestoreOutcome::Undone, RestoreOutcome::Undone], true)]
#[case::exchanged_the_first(exchanging([Write::Completed(None)]), [RestoreOutcome::Restored, RestoreOutcome::Undone, RestoreOutcome::Undone], true)]
#[case::overwrites_the_second(exchanging([Write::Completed(None), Write::Begun]), [RestoreOutcome::Restored, RestoreOutcome::Lost, RestoreOutcome::Undone], true)]
#[case::exchanges_files_on_a_disk(exchanging([Write::Completed(None), Write::Completed(None), Write::Begun]), [RestoreOutcome::Restored, RestoreOutcome::Restored, RestoreOutcome::Undecided], true)]
#[case::starts_the_apps_again(RestoreStage::Activating { owners: BTreeSet::new(), completed: exchanged() }, [RestoreOutcome::Restored; 3], false)]
#[case::removes_what_it_no_longer_needs(RestoreStage::Ending(exchanged()), [RestoreOutcome::Restored; 3], false)]
#[tokio::test]
async fn a_restore_says_what_giving_it_up_leaves_and_holds_an_apply_up_while_it_cannot_finish_alone(
    #[case] stage: RestoreStage,
    #[case] left: [RestoreOutcome; 3],
    #[case] waits: bool,
    #[values(None, Some(CARTS), Some(FILES), Some(MEDIA))] gone: Option<&str>,
) -> Outcome {
    let (checkout, is_exchanged) = (three_machines()?, matches!(stage, RestoreStage::Activating { .. } | RestoreStage::Ending(_)));
    checkout.place(&restore_address(), Request::open(carts_files_and_media(checkout.host.started + SignedDuration::from_hours(24))?, stage)).await?;
    let losing = gone.map(|machine| Address::from(&literal!(Id<Machine>, machine)).operation());
    checkout.update(|state| losing.iter().for_each(|machine| state.place(machine, lost(MachineStage::Fencing)))).await?;

    let withdrawal = checkout.operate("backup restore", async |operator| operator.withdrawal(None).await).await?;
    let Withdrawal { id, remains: Remains::Data { outcomes }, .. } = withdrawal else { return Err(format!("no restore of data in {withdrawal:?}").into()) };
    let is_final = |on, outcome| is_exchanged || on == FILES && outcome != RestoreOutcome::Undone;
    let want = [CARTS, FILES, MEDIA].into_iter().zip(left).map(|(on, outcome)| if gone == Some(on) && !is_final(on, outcome) { RestoreOutcome::Unreached } else { outcome });
    let outcomes = outcomes.into_iter().map(|entry| entry.outcome).collect::<Vec<_>>();
    assert_eq!((id, outcomes), (RESTORE, want.collect()), "files are written in place, so they stay lost or restored whether their machine returns or not, as does what was exchanged");

    let applied = checkout.beside(document(&backend("tools").environments(environment("production")))?)?.apply().await;
    assert_eq!(is_refused(&applied, restore_address()), waits, "{:?}", applied.err());
    Ok(())
}

#[tokio::test]
async fn former_data_stays_where_it_is_once_its_server_serves_from_another_machine() -> Outcome {
    let checkout = three_machines()?;
    let writes = BTreeMap::from([0, 1].map(|entry| (entry, Write::Completed(None))));
    checkout.place(&restore_address(), Request::completed(carts_files_and_media(Timestamp::UNIX_EPOCH)?, CompletedRestore { writes, .. })).await?;
    let (server, moved) = (CARTS.parse()?, Instance { members: BTreeMap::from([(Location::Machine(literal!(Id<Machine>, FILES)), Member { .. })]), .. });
    checkout.update(|state| state.services.instances.insert(server, moved)).await?;

    let forgetting = checkout.operate("backup forget", async |operator| operator.former_data(RESTORE).await?.apply(operator).await);
    assert!(is_refused(&forgetting.await, CARTS), "the files are still where the restore left their former version");
    Ok(())
}
