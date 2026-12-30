use core::error::Error;
use std::collections::{BTreeMap, BTreeSet};

use jiff::Timestamp;
use rstest::rstest;
use serde::Deserialize;
use serde_json::{Value, json};
use uuid::Uuid;
use zirbana::reference::{Address, Segment};
use zirbana::{Project, project::Version};
use zirbana_accounts_tests::Outcome;
use zirbana_deployment::DeploymentError;
use zirbana_deployment::continuity::recovery::{Withdrawal, former};
use zirbana_deployment::host::{DefinitionSource, Run};
use zirbana_deployment::requests::backups::BackupRestore;
use zirbana_deployment::requests::invoke;
use zirbana_deployment::state::availability::Confirmation;
use zirbana_deployment::state::work::continuity::{CompletedRestore, Exchange, Pause, Restoration, RestoreOutcome, RestoreStage, Write};
use zirbana_deployment::state::work::lifecycle::{LossStage, MachineLoss};
use zirbana_deployment::state::work::{self, Infrastructure};
use zirbana_provisioning::graph::Action;
use zirbana_provisioning::outputs::Outputs;
use zirbana_provisioning::record::Record;
use zirbana_terminal::capture::Capture;

use crate::environments::Checkout;

// --- [VALUES] --------------------------------------------------------------------------

const RESTORE: Uuid = Uuid::from_u128(1);

const CARTS: &str = "machine:carts";

const FILES: &str = "machine:files";

// --- [TYPES] ---------------------------------------------------------------------------

#[derive(Debug, Deserialize)]
#[serde(tag = "kind", content = "value", rename_all = "camelCase")]
enum Preview {
    Withdrawal(Withdrawal),
}

// --- [FIXTURES] ------------------------------------------------------------------------

fn two_machines() -> Outcome<Checkout> {
    let machines = [CARTS, FILES].map(|id| json!({ "id": id, "capacity": { "ssh": { "host": "203.0.113.7" } } }));
    let environment = json!({ "id": "environment:production", "machines": machines, "backup": { "store": { "aws.s3": { "bucket": "archives" } } } });
    let declared = serde_json::to_vec(&json!({ "schema": Version::VERSION, "backend": "tools", "environments": [environment] }))?;
    let mut trial = Checkout::of(Project::from_json(&declared)?.into_document())?;
    trial.host.definition = DefinitionSource::Document(declared.into());
    Ok(trial)
}

fn carts_and_files() -> Outcome<Restoration> {
    let entry = |data: &Value, [service, name]: [&str; 2], machine: &str, owner: &str, change: &Value| {
        let archive = json!({
            "subject": { "service": service, "name": name }, "id": Uuid::from_u128(7), "captured": "2026-12-24T14:05:00Z", "expiry": "scheduled",
            "bytes": 1024, "sha256": "0".repeat(64), "hold": null, "description": {}
        });
        json!({ "data": data, "source": { "kind": "archive", "archive": archive, "on": machine }, "owners": [owner], "change": change })
    };
    let carts = json!({ "kind": "keyValue", "engine": "valkey", "volume": "carts-data", "created": null, "currentKeys": 2, "archivedKeys": 1, "capacity": { "kind": "sufficient" } });
    let files = json!({ "kind": "volume", "volume": "files", "created": null });
    let entries = [
        entry(&json!({ "keyValue": "carts" }), ["carts", "0"], CARTS, "app:shop/kv:cart", &carts),
        entry(&json!({ "volume": "volume:files" }), ["volume:files", "volume"], FILES, "volume:files", &files),
    ];
    let (store, keep_until) = (json!({ "aws.s3": { "bucket": "archives" } }), "2027-12-24T14:05:00Z");
    Ok(serde_path_to_error::deserialize(json!({ "id": RESTORE, "backend": "tools", "environment": "production", "store": store, "scope": "databases", "keepUntil": keep_until, "entries": entries }))?)
}

fn restore_address() -> Outcome<Address> { Ok(Address::from(Segment::Backup).child(Segment::Snapshot(format!("restore-{RESTORE}").parse()?))) }

fn exchanging<const WRITTEN: usize>(writes: [Write; WRITTEN]) -> RestoreStage {
    RestoreStage::Exchanging { pause: Pause::default(), exchange: Exchange { writes: writes.into_iter().enumerate().collect(), ..Exchange::default() } }
}

// --- [TESTS] ---------------------------------------------------------------------------

#[rstest]
#[case::reserves_its_archives(RestoreStage::Reserving, [RestoreOutcome::Undone; 2])]
#[case::loads_beside_what_serves(RestoreStage::Loading { loaded: BTreeSet::from([0]) }, [RestoreOutcome::Undone; 2])]
#[case::stopped_the_writers(RestoreStage::Preserving(Pause::default()), [RestoreOutcome::Undone; 2])]
#[case::wrote_nothing(exchanging([]), [RestoreOutcome::Undone; 2])]
#[case::exchanges_the_first(exchanging([Write::Begun]), [RestoreOutcome::Undecided, RestoreOutcome::Undone])]
#[case::exchanged_the_first(exchanging([Write::Completed]), [RestoreOutcome::Restored, RestoreOutcome::Undone])]
#[case::overwrites_the_second(exchanging([Write::Completed, Write::Begun]), [RestoreOutcome::Restored, RestoreOutcome::Lost])]
#[tokio::test]
async fn a_preview_of_giving_a_restore_up_says_what_each_stage_leaves_behind(
    #[case] stage: RestoreStage,
    #[case] left: [RestoreOutcome; 2],
    #[values(None, Some(CARTS), Some(FILES))] lost: Option<&str>,
) -> Outcome {
    let (trial, work, address, mut restoring) = (two_machines()?, carts_and_files()?, restore_address()?, Record::<Infrastructure>::default());
    restoring.intend(&address, Action::Run, work.into(), Some(stage.into()), None)?;
    let losing = lost.map(|machine| {
        let (machine, mut record) = (machine.parse::<Address>()?, Record::<Infrastructure>::default());
        let loss = MachineLoss { since: Timestamp::UNIX_EPOCH, confirmation: Confirmation::Supplier { reason: "terminated".to_owned() }, abandons: None, resumes: None };
        record.intend(&machine.operation(), Action::Run, loss.into(), Some(LossStage::Fencing.into()), None)?;
        Ok::<_, Box<dyn Error>>((machine, record))
    });
    let losing = losing.transpose()?;
    trial.update(|state| (state.records.insert(address, restoring), state.operations.extend(losing))).await?;

    let request = serde_path_to_error::deserialize::<_, BackupRestore>(json!({ "environment": "production", "withdraw": true }))?;
    let answered = invoke(request, &Run::new("backup restore", trial.host.started), &trial.host, Capture::default).await.map_err(|(failure, _)| failure)?;
    let Preview::Withdrawal(Withdrawal { id, outcomes, .. }) = serde_path_to_error::deserialize(answered.result)?;
    let outcomes = outcomes.into_iter().map(|entry| entry.outcome).collect::<Vec<_>>();
    let expected = [CARTS, FILES].into_iter().zip(left).map(|(on, outcome)| if lost == Some(on) && outcome != RestoreOutcome::Lost { RestoreOutcome::Unreached } else { outcome });
    assert_eq!((id, outcomes), (RESTORE, expected.collect::<Vec<_>>()), "files that were half written stay lost, whether their machine returns or not");
    Ok(())
}

#[tokio::test]
async fn former_data_stays_where_it_is_once_its_server_serves_from_another_machine() -> Outcome {
    let (trial, address, mut restored) = (two_machines()?, restore_address()?, Record::<Infrastructure>::default());
    let work = Restoration { keep_until: Timestamp::UNIX_EPOCH, ..carts_and_files()? };
    restored.intend(&address, Action::Run, work.into(), Some(RestoreStage::Reserving.into()), None)?;
    let outcomes = BTreeMap::from([(0, RestoreOutcome::Restored), (1, RestoreOutcome::Restored)]);
    restored.complete(Outputs::new(work::Outputs::Restoration(CompletedRestore { outcomes, ..CompletedRestore::default() })));
    let services = serde_path_to_error::deserialize(json!({ "instances": { "carts": { "ownership": null, "secrets": {}, "shares": {}, "members": { FILES: { "ports": {} } } } } }))?;
    trial.update(|state| (state.records.insert(address, restored), state.services = services)).await?;

    let run = Run::new("backup forget", trial.host.started);
    let planned = former::plan(&run, &trial.document, &trial.environment, &trial.host, RESTORE).await?;
    let refused = Box::pin(planned.apply(&run, &trial.document, &trial.host)).await;
    assert!(matches!(&refused, Err(DeploymentError::Destination { reason, .. }) if reason.contains("on carts, and it is on files now")), "{refused:?}");
    Ok(())
}
