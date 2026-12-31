use std::collections::BTreeSet;

use rstest::rstest;
use uuid::Uuid;
use zirbana_jobs::PositiveDuration;
use zirbana_jobs::postgres::homes::{Databases, Reading, Transfer};
use zirbana_jobs::postgres::moves::Obstacle;
use zirbana_jobs::postgres::schema::{Contents, Installation, Installed, OpenMove, QueueDefinition, QueueLocation, QueueStorage, Receiver, StoredQueue, StreamStorage};

// --- [FIXTURES] ------------------------------------------------------------------------

const RECEIPTS: &str = "receipts";
const REFUNDS: &str = "refunds";
const MOVE: Uuid = Uuid::from_u128(7);
const HOME: QueueLocation = QueueLocation::Local(QueueStorage { retention: PositiveDuration::week(), stream: None });
const SENDER: QueueLocation = QueueLocation::Remote { destination: None, receiver: None, is_stream: false };

type Database = &'static str;

#[derive(Debug, Clone)]
struct Row {
    location: QueueLocation,
    moving: Option<OpenMove>,
    holds_records: bool,
    is_retired: bool = false,
    former: &'static [Database],
}

#[derive(Debug, Clone)]
enum Answer {
    Holds(Vec<(&'static str, Row)>),
    Silent { stores: &'static [&'static str] },
}

const fn origin(database: Database) -> Uuid {
    match database.as_bytes() {
        b"shop" => Uuid::from_u128(1),
        b"mail" => Uuid::from_u128(2),
        b"archive" => Uuid::from_u128(3),
        b"vault" => Uuid::from_u128(4),
        _ => Uuid::max(),
    }
}

const STORED: Row = filled(HOME, None);
const EMPTY: Row = empty(HOME, None);
const NOTHING: Answer = Answer::Holds(Vec::new());
const SILENT: Answer = Answer::Silent { stores: &[] };

const fn filled(location: QueueLocation, moving: Option<OpenMove>) -> Row { Row { location, moving, holds_records: true, former: &[], .. } }

const fn empty(location: QueueLocation, moving: Option<OpenMove>) -> Row { Row { location, moving, holds_records: false, former: &[], .. } }

const fn remote(receiver: Database) -> QueueLocation { QueueLocation::Remote { destination: None, receiver: Some(Receiver { origin: origin(receiver), former: BTreeSet::new() }), is_stream: false } }

const fn sends_to(receiver: Database) -> Row { filled(remote(receiver), None) }

const fn streams_to(receiver: Database) -> Row {
    filled(QueueLocation::Remote { destination: None, receiver: Some(Receiver { origin: origin(receiver), former: BTreeSet::new() }), is_stream: true }, None)
}

const fn sent_all_to(receiver: Database) -> Row { empty(remote(receiver), None) }

const fn frozen_for(target: Database) -> Row { filled(SENDER, Some(OpenMove::Departing { id: MOVE, target: origin(target) })) }

const fn reserved_from(source: Database) -> Row { empty(SENDER, Some(OpenMove::Arriving { id: MOVE, source: origin(source) })) }

fn copied_from(source: &'static [Database; 1]) -> Row { Row { former: source, ..filled(HOME, Some(OpenMove::Arriving { id: MOVE, source: origin(source[0]) })) } }

fn retired(row: Row) -> Row { Row { is_retired: true, ..row } }

fn taken_over_from(former: &'static [Database]) -> Row { Row { former, ..STORED } }

fn receipts(row: Row) -> Answer { Answer::Holds(vec![(RECEIPTS, row)]) }

fn installation(database: Database, rows: &[(&str, Row)]) -> Installation {
    let stored = rows.iter().map(|(name, Row { location, moving, holds_records, is_retired, former })| {
        let contents = holds_records.then_some(Contents::Records).into_iter().collect();
        let former = former.iter().map(|&former| (origin(former), MOVE)).collect();
        let definition = QueueDefinition { name: (*name).to_owned(), address: None, senders: Vec::new(), location: location.clone() };
        ((*name).to_owned(), StoredQueue { definition, moving: *moving, former, route: Uuid::nil(), is_retired: *is_retired, contents })
    });
    Installation { origin: origin(database), queues: stored.collect(), ..Installation::default() }
}

fn read(answers: &[(Database, Answer)]) -> Vec<(Database, Result<Installed, BTreeSet<String>>)> {
    let read = answers.iter().map(|(database, answer)| match answer {
        Answer::Holds(rows) => (*database, Ok(Installed::Current(installation(database, rows)))),
        Answer::Silent { stores } => (*database, Err(stores.iter().map(|&queue| queue.to_owned()).collect())),
    });
    read.collect()
}

fn declared(name: &str, location: QueueLocation) -> QueueDefinition { QueueDefinition { name: name.to_owned(), address: None, senders: Vec::new(), location } }

fn exchange<'read>(read: &'read [(Database, Result<Installed, BTreeSet<String>>)], declared: &'read [(Database, Vec<QueueDefinition>)], leaving: &[Database]) -> Databases<'read, Database> {
    let readings = read.iter().map(|(database, installed)| (database, Reading { installed: installed.as_ref(), is_leaving: leaving.contains(database) }));
    Databases::new(readings, declared.iter().map(|(database, queues)| (database, queues)))
}

const fn moved(from: &'static Database, to: &'static Database, holder: &'static Database, senders: Vec<&'static Database>) -> Transfer<'static, Database> {
    Transfer::Move { from, to, senders, holder, obstacle: None }
}

#[track_caller]
fn assert_transfers<const COUNT: usize>(answers: &[(Database, Answer)], homes: [(&str, Database); COUNT], transfers: &[Transfer<'_, Database>; COUNT]) {
    let read = read(answers);
    let databases = exchange(&read, &[], &[]);
    assert_eq!(homes.each_ref().map(|(queue, home)| databases.transfer(queue, home)), *transfers, "{homes:?} with {answers:?}");
}

// --- [TESTS] ---------------------------------------------------------------------------

#[rstest]
#[case::before_anybody_declared_it([("shop", NOTHING), ("mail", NOTHING)], Transfer::New)]
#[case::while_a_database_without_it_is_silent([("archive", SILENT), ("mail", NOTHING)], Transfer::New)]
#[case::with_a_sender([("shop", receipts(sends_to("mail"))), ("mail", receipts(STORED))], Transfer::Settled)]
#[case::without_a_job([("shop", receipts(sent_all_to("mail"))), ("mail", receipts(EMPTY))], Transfer::Settled)]
#[case::before_the_messages_on_their_way_to_it_arrived([("shop", receipts(sends_to("mail"))), ("mail", receipts(EMPTY))], Transfer::Settled)]
#[case::while_only_a_sender_knows_it([("shop", receipts(sends_to("mail"))), ("mail", NOTHING)], Transfer::New)]
#[case::while_an_empty_queue_stays_elsewhere([("archive", receipts(EMPTY)), ("mail", receipts(STORED))], Transfer::Settled)]
#[case::while_a_database_that_stored_it_is_silent([("archive", Answer::Silent { stores: &[RECEIPTS] }), ("mail", receipts(STORED))], Transfer::Settled)]
fn a_queue_at_home_stays(#[case] answers: [(Database, Answer); 2], #[case] transfer: Transfer<'static, Database>) { assert_transfers(&answers, [(RECEIPTS, "mail")], &[transfer]); }

#[rstest]
#[case::to_a_database_without_it(receipts(STORED), NOTHING, &"archive")]
#[case::to_an_empty_queue(receipts(STORED), receipts(EMPTY), &"archive")]
#[case::to_its_former_sender(receipts(STORED), receipts(sends_to("archive")), &"archive")]
#[case::once_reserved(receipts(STORED), receipts(reserved_from("archive")), &"archive")]
#[case::once_frozen(receipts(frozen_for("mail")), receipts(reserved_from("archive")), &"archive")]
#[case::once_copied(receipts(frozen_for("mail")), receipts(copied_from(&["archive"])), &"mail")]
#[case::once_released(receipts(sent_all_to("mail")), receipts(copied_from(&["archive"])), &"mail")]
fn a_queue_moves_home_from_any_stage_and_names_the_senders_that_have_not_followed(
    #[case] archive: Answer,
    #[case] mail: Answer,
    #[case] holder: &'static Database,
    #[values("archive", "mail")] receiver: Database,
) {
    let answers = [("archive", archive), ("mail", mail), ("shop", receipts(sends_to(receiver)))];
    let senders = (receiver == "archive").then_some(&"shop").into_iter().collect();
    assert_transfers(&answers, [(RECEIPTS, "mail")], &[moved(&"archive", &"mail", holder, senders)]);
}

#[test]
fn a_message_on_its_way_to_an_empty_queue_moves_with_it() {
    let answers = [("archive", receipts(EMPTY)), ("mail", NOTHING), ("shop", receipts(sends_to("archive")))];
    assert_transfers(&answers, [(RECEIPTS, "mail")], &[moved(&"archive", &"mail", &"archive", vec![&"shop"])]);
}

#[test]
fn two_queues_change_places() {
    let answers = [("mail", Answer::Holds(vec![(RECEIPTS, STORED), (REFUNDS, sends_to("shop"))])), ("shop", Answer::Holds(vec![(RECEIPTS, sends_to("mail")), (REFUNDS, STORED)]))];
    let transfers = [moved(&"mail", &"shop", &"mail", Vec::new()), moved(&"shop", &"mail", &"shop", Vec::new())];
    assert_transfers(&answers, [(RECEIPTS, "shop"), (REFUNDS, "mail")], &transfers);
}

#[rstest]
#[case::reserved(STORED, reserved_from("archive"), &"archive")]
#[case::frozen(frozen_for("mail"), reserved_from("archive"), &"archive")]
#[case::copied(frozen_for("mail"), copied_from(&["archive"]), &"mail")]
#[case::released(sent_all_to("mail"), copied_from(&["archive"]), &"mail")]
#[case::released_and_reserved_for_the_way_back(reserved_from("mail"), copied_from(&["archive"]), &"mail")]
fn an_open_move_ends_before_the_next_one_begins(#[case] archive: Row, #[case] mail: Row, #[case] holder: &'static Database) {
    let answers = [("archive", receipts(archive)), ("mail", receipts(mail)), ("shop", receipts(sends_to("archive")))];
    assert_transfers(&answers, [(RECEIPTS, "shop")], &[moved(&"archive", &"mail", holder, vec![&"shop"])]);
}

#[test]
fn a_reservation_left_behind_by_a_failover_is_the_first_thing_to_end() {
    let answers = [("archive", receipts(sent_all_to("vault"))), ("mail", receipts(reserved_from("archive"))), ("vault", receipts(STORED))];
    assert_transfers(&answers, [(RECEIPTS, "mail")], &[moved(&"archive", &"mail", &"mail", Vec::new())]);
}

#[rstest]
#[case::that_is_gone([("archive", receipts(frozen_for("vault"))), ("mail", receipts(taken_over_from(&["archive", "vault"])))])]
#[case::that_passed_it_on([("archive", receipts(frozen_for("vault"))), ("mail", receipts(taken_over_from(&["archive", "vault"]))), ("vault", receipts(sent_all_to("mail")))])]
fn a_former_home_that_is_frozen_for_one_in_between_gives_up_its_copy_to_the_present_home<const COUNT: usize>(#[case] answers: [(Database, Answer); COUNT]) {
    assert_transfers(&answers, [(RECEIPTS, "mail")], &[moved(&"archive", &"mail", &"mail", Vec::new())]);
}

#[rstest]
#[case::which_leads_on(receipts(sent_all_to("mail")))]
#[case::which_forgot_the_queue(NOTHING)]
#[case::which_is_silent(SILENT)]
fn a_sender_that_was_away_during_the_move_leaves_the_queue_at_home(#[case] archive: Answer, #[values(&["archive"], &["vault", "archive"])] former: &'static [Database]) {
    let answers = [("archive", archive), ("mail", receipts(taken_over_from(former))), ("shop", receipts(sends_to("archive")))];
    assert_transfers(&answers, [(RECEIPTS, "mail")], &[Transfer::Settled]);
}

#[rstest]
#[case::home([("archive", receipts(STORED)), ("mail", SILENT)], &"mail")]
#[case::store_that_is_recorded([("archive", Answer::Silent { stores: &[RECEIPTS] }), ("mail", NOTHING)], &"archive")]
#[case::store_that_its_drained_sender_names([("archive", SILENT), ("mail", NOTHING), ("shop", receipts(sent_all_to("archive")))], &"archive")]
#[case::store_beside_an_empty_home([("archive", SILENT), ("mail", receipts(EMPTY)), ("shop", receipts(sent_all_to("archive")))], &"archive")]
#[case::store_beside_the_one_that_answers([("archive", Answer::Silent { stores: &[RECEIPTS] }), ("shop", receipts(STORED))], &"archive")]
#[case::source_of_a_released_move([("archive", SILENT), ("mail", receipts(copied_from(&["archive"])))], &"archive")]
fn a_silent_database_holds_back_what_depends_on_it<const COUNT: usize>(#[case] answers: [(Database, Answer); COUNT], #[case] unread: &'static Database) {
    assert_transfers(&answers, [(RECEIPTS, "mail")], &[Transfer::Withheld { unread: vec![unread] }]);
}

#[rstest]
#[case::store_of_another_queue([("archive", Answer::Silent { stores: &[REFUNDS] }), ("shop", receipts(STORED))])]
#[case::bystander_of_an_open_move([("archive", Answer::Silent { stores: &[RECEIPTS] }), ("shop", receipts(frozen_for("mail"))), ("mail", receipts(reserved_from("shop")))])]
fn a_silent_database_holds_nothing_else_back<const COUNT: usize>(#[case] answers: [(Database, Answer); COUNT]) {
    assert_transfers(&answers, [(RECEIPTS, "mail")], &[moved(&"shop", &"mail", &"shop", Vec::new())]);
}

#[rstest]
#[case::two_stores([("archive", receipts(STORED)), ("mail", receipts(STORED))], Transfer::Divided { stores: vec![&"archive", &"mail"] })]
#[case::an_empty_store_with_a_sender([("archive", receipts(EMPTY)), ("mail", receipts(STORED)), ("shop", receipts(sends_to("archive")))], Transfer::Divided { stores: vec![&"archive", &"mail"] })]
#[case::home_made_again([("shop", receipts(sends_to("vault"))), ("mail", receipts(EMPTY))], Transfer::Lost { senders: vec![&"shop"] })]
#[case::sender_of_a_lost_database_beside_a_store([("archive", receipts(STORED)), ("mail", NOTHING), ("shop", receipts(sends_to("vault")))], Transfer::Lost { senders: vec![&"shop"] })]
#[case::source_gone_after_the_release([("shop", receipts(sends_to("mail"))), ("mail", receipts(copied_from(&["vault"])))], Transfer::Orphaned { database: &"mail" })]
#[case::target_gone_after_the_freeze([("shop", receipts(frozen_for("vault"))), ("mail", NOTHING)], Transfer::Orphaned { database: &"shop" })]
fn a_queue_nobody_can_place_names_its_databases<const COUNT: usize>(#[case] answers: [(Database, Answer); COUNT], #[case] transfer: Transfer<'static, Database>) {
    assert_transfers(&answers, [(RECEIPTS, "mail")], &[transfer]);
}

#[rstest]
#[case::messages_of_another_kind_at_the_new_home(HOME, receipts(streams_to("archive")), Obstacle::Taken)]
#[case::another_kind(QueueLocation::Local(QueueStorage { retention: PositiveDuration::week(), stream: Some(StreamStorage::default()) }), NOTHING, Obstacle::OtherKind)]
fn a_declared_queue_that_cannot_move_says_why(#[case] location: QueueLocation, #[case] mail: Answer, #[case] obstacle: Obstacle) {
    let (read, declared) = (read(&[("archive", receipts(STORED)), ("mail", mail)]), [("mail", vec![declared(RECEIPTS, location)])]);
    let transfers = exchange(&read, &declared, &[]).transfers().map(|(.., transfer)| transfer).collect::<Vec<_>>();
    assert_eq!(transfers, [Transfer::Move { from: &"archive", to: &"mail", senders: Vec::new(), holder: &"archive", obstacle: Some(obstacle) }]);
}

#[test]
fn a_sender_names_the_home_of_its_queue_and_delivers_there() {
    let (read, declared) = (read(&[("mail", receipts(STORED)), ("shop", NOTHING)]), [("mail", vec![declared(RECEIPTS, HOME)]), ("shop", vec![declared(RECEIPTS, SENDER)])]);
    let databases = exchange(&read, &declared, &[]);
    let definitions = databases.definitions(&"shop").into_iter().map(|queue| (queue.destination().map(str::to_owned), queue.receiver())).collect::<Vec<_>>();
    assert_eq!(definitions, [(Some("mail".to_owned()), Some(origin("mail")))]);
    assert_eq!((databases.destinations(&"shop"), databases.senders(&"mail").collect::<Vec<_>>()), ([&"mail"].into(), vec![&"shop"]));
    assert_eq!((databases.receives(&"mail"), databases.receives(&"shop")), (true, false));
}

#[test]
fn a_queue_that_moves_stays_defined_where_it_is() {
    let (read, declared) = (read(&[("archive", receipts(STORED)), ("mail", NOTHING)]), [("mail", vec![declared(RECEIPTS, HOME)])]);
    let databases = exchange(&read, &declared, &[]);
    assert_eq!((databases.definitions(&"archive"), databases.definitions(&"mail")), (vec![self::declared(RECEIPTS, HOME)], Vec::new()));
}

#[rstest]
#[case::while_its_queue_has_to_move([("archive", receipts(STORED)), ("mail", NOTHING)], &["archive"], &[])]
#[case::while_another_one_is_silent([("archive", NOTHING), ("mail", SILENT)], &["archive"], &[])]
#[case::until_its_queue_has_left([("archive", Answer::Holds(vec![(RECEIPTS, retired(sent_all_to("mail")))])), ("mail", receipts(taken_over_from(&["archive"])))], &[], &["archive"])]
fn a_leaving_database_is_awaited(#[case] answers: [(Database, Answer); 2], #[case] awaited: &[Database], #[case] drained: &[Database]) {
    let (read, declared) = (read(&answers), [("mail", vec![declared(RECEIPTS, HOME)])]);
    let databases = exchange(&read, &declared, &["archive"]);
    assert_eq!((databases.awaited(), databases.drained()), (awaited.iter().collect(), drained.iter().collect()), "{answers:?}");
}
