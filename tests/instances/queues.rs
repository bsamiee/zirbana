use core::error::Error;
use core::num::NonZero;
use core::time::Duration;
use std::collections::BTreeMap;

use rstest::rstest;
use zirbana::errors::InvalidValue;
use zirbana::names::Name;
use zirbana::reference::{Id, Owner};
use zirbana_deployment::services::queues::{QueueChange, QueueState, changes, queue_definitions};
use zirbana_jobs::PositiveDuration;
use zirbana_jobs::postgres::schema::{QueueDefinition, QueueLocation, StreamStorage};
use zirbana_placement::services::{Home, Work};
use zirbana_postgres::roles::RoleNames;

// --- [VALUES] --------------------------------------------------------------------------

const DATABASE: &str = "api_db";
const RELAY: &str = "api_db_mover";
const SENDER: &str = "media_transcodejobs";
const PARTITION: NonZero<u32> = NonZero::new(5_000).unwrap();

// --- [FIXTURES] ------------------------------------------------------------------------

fn names() -> RoleNames { RoleNames { writer: DATABASE.to_owned(), reader: "api_db_read".to_owned(), owner: "api_db_owner".to_owned(), additional: vec![RELAY.to_owned()] } }

fn local(hours: u64, senders: &[&str]) -> Result<QueueLocation, Box<dyn Error>> {
    let retention = PositiveDuration::new(Duration::from_hours(hours)).ok_or("a positive retention")?;
    Ok(QueueLocation::Local { retention, senders: senders.iter().map(|&sender| sender.to_owned()).collect() })
}

fn queue(name: &str, location: QueueLocation) -> QueueDefinition { QueueDefinition { name: name.to_owned(), stream: None, location } }

fn wanted() -> Result<[QueueDefinition; 4], Box<dyn Error>> {
    Ok([
        queue("transcoded", local(24, &[SENDER])?),
        queue("uploads", QueueLocation::Remote { app: "media".to_owned() }),
        QueueDefinition { stream: Some(StreamStorage { partition_size: PARTITION, max_bytes: None }), ..queue("api_clicks", local(24, &[])?) },
        QueueDefinition { stream: Some(StreamStorage::default()), ..queue("api_events", QueueLocation::Remote { app: "api".to_owned() }) },
    ])
}

fn define(queue: &QueueDefinition) -> QueueChange { QueueChange::Define { database: DATABASE.to_owned(), queue: queue.clone() } }

fn grant_worker() -> QueueChange { QueueChange::GrantWorker { database: DATABASE.to_owned(), role: DATABASE.to_owned() } }

fn grant_producer() -> QueueChange { QueueChange::GrantProducer { database: DATABASE.to_owned(), role: SENDER.to_owned() } }

// --- [TESTS] ---------------------------------------------------------------------------

#[test]
fn a_fresh_database_installs_the_declared_queues_and_streams_before_granting_use() -> Result<(), Box<dyn Error>> {
    let declared = || -> Result<_, InvalidValue> {
        let [transcoded, uploads] = ["transcoded", "uploads"].map(Name::try_new);
        let senders = BTreeMap::from([(Owner::App { app: Id::parse_name("media")?, key: "transcodeJobs".parse()? }, 2)]);
        let queues = [
            Work { name: Owner::Backend { name: transcoded? }, home: Home::Here { retention: "1d".parse()?, partition: None, senders } },
            Work { name: Owner::Backend { name: uploads? }, home: Home::There(Id::parse_name("media")?) },
        ];
        let clicks = Home::Here { retention: "1d".parse()?, partition: Some(PARTITION), senders: BTreeMap::new() };
        let streams = [
            Work { name: Owner::App { app: Id::parse_name("api")?, key: "clicks".parse()? }, home: clicks },
            Work { name: Owner::App { app: Id::parse_name("api")?, key: "events".parse()? }, home: Home::There(Id::parse_name("api")?) },
        ];
        Ok(queue_definitions(&queues.into(), &streams.into()))
    };
    let (definitions, producers) = declared()?;
    let expected = wanted()?;
    assert_eq!((definitions.as_slice(), producers), (expected.as_slice(), [(SENDER.to_owned(), 2)].into()), "the sender's process demand travels with its database role");
    let installed = QueueChange::ReconcileSchema { database: DATABASE.to_owned(), relay: RELAY.to_owned() };
    let all = core::iter::once(installed).chain(expected.iter().map(define)).chain([grant_worker(), grant_producer()]).collect::<Vec<_>>();
    assert_eq!(changes(&names(), &definitions, None), all);
    Ok(())
}

#[rstest]
#[case::intact(|_: &mut QueueState| Ok(()), |_: &[QueueDefinition]| vec![])]
#[case::queue_removed(|state: &mut QueueState| { state.queues.retain(|queue| queue.name != "uploads"); Ok(()) }, |wanted: &[QueueDefinition]| vec![define(&wanted[1])])]
#[case::retention_changed(|state: &mut QueueState| { state.queues[0].location = local(48, &[SENDER])?; Ok(()) }, |wanted: &[QueueDefinition]| vec![define(&wanted[0])])]
#[case::sender_omitted(|state: &mut QueueState| { state.queues[0].location = local(24, &[])?; Ok(()) }, |wanted: &[QueueDefinition]| vec![define(&wanted[0])])]
#[case::partition_changed(|state: &mut QueueState| { state.queues[2].stream = Some(StreamStorage::default()); Ok(()) }, |wanted: &[QueueDefinition]| vec![define(&wanted[2])])]
#[case::receiver_changed(|state: &mut QueueState| { state.queues[1].location = QueueLocation::Remote { app: "old".to_owned() }; Ok(()) }, |wanted: &[QueueDefinition]| vec![define(&wanted[1])])]
#[case::worker_use_revoked(|state: &mut QueueState| { state.workers.clear(); Ok(()) }, |_: &[QueueDefinition]| vec![grant_worker()])]
#[case::sender_grant_revoked(|state: &mut QueueState| { state.producers.clear(); state.grantees.clear(); Ok(()) }, |_: &[QueueDefinition]| vec![grant_producer()])]
#[case::a_former_sender_keeps_a_grant_while_the_current_one_loses_its_own(
    |state: &mut QueueState| { state.producers = vec!["media_former".to_owned()]; state.grantees = vec!["media_former".to_owned()]; Ok(()) },
    |_: &[QueueDefinition]| vec![QueueChange::RevokeProducer { database: DATABASE.to_owned(), role: "media_former".to_owned() }, grant_producer()]
)]
fn queue_drift_is_repaired_at_the_affected_queue_or_grant(
    #[case] edit: fn(&mut QueueState) -> Result<(), Box<dyn Error>>,
    #[case] expected: fn(&[QueueDefinition]) -> Vec<QueueChange>,
) -> Result<(), Box<dyn Error>> {
    let wanted = wanted()?;
    let mut state = QueueState { queues: wanted.to_vec(), workers: vec![DATABASE.to_owned()], producers: vec![SENDER.to_owned()], grantees: vec![DATABASE.to_owned(), SENDER.to_owned()] };
    edit(&mut state)?;
    assert_eq!(changes(&names(), &wanted, Some(&state)), expected(&wanted));
    Ok(())
}
