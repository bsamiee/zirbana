use std::collections::{BTreeMap, BTreeSet};

use rstest::rstest;
use uuid::Uuid;
use zirbana_jobs::postgres::homes::{Databases, Reading, Transfer};
use zirbana_jobs::postgres::moves::{Obstacle, Step};
use zirbana_jobs::postgres::schema::{Contents, Installation, Installed, QueueDefinition, QueueLocation, Receiver, Stage, StoredQueue, StreamStorage};
use zirbana_jobs_tests::postgres::{local, stream};

use self::Answer::{Holds, Nothing, Silent};

// --- [VALUES] --------------------------------------------------------------------------

const RECEIPTS: &str = "receipts";
const MOVE: Uuid = Uuid::from_u128(7);
const LATER: Uuid = Uuid::from_u128(8);

// --- [TYPES] ---------------------------------------------------------------------------

#[derive(Debug, Clone)]
enum Answer {
    Holds(Box<StoredQueue>),
    Nothing,
    Silent { stores_it: bool },
}

// --- [FIXTURES] ------------------------------------------------------------------------

fn holds(queue: StoredQueue) -> Answer { Holds(Box::new(queue)) }
fn origin(database: &str) -> Uuid { Uuid::from_u128(database.bytes().fold(0, |id, byte| (id << 8) | u128::from(byte))) }
fn sender(is_stream: bool) -> QueueDefinition { QueueDefinition { location: QueueLocation::Remote { destination: None, receiver: None, is_stream }, ..local(RECEIPTS) } }

fn holding(definition: QueueDefinition, stage: Stage, route: Uuid) -> StoredQueue {
    StoredQueue { definition, stage, former: BTreeMap::new(), route, is_retired: false, contents: BTreeSet::from([Contents::Records]) }
}

fn serving() -> StoredQueue { holding(local(RECEIPTS), Stage::Serving, LATER) }
fn sends_to(receiver: &str) -> StoredQueue { holding(sender(false), Stage::Sending(Some(origin(receiver))), LATER) }
fn frozen_for(target: &str) -> StoredQueue { holding(sender(false), Stage::Frozen(origin(target)), MOVE) }
fn reserved_from(source: &str) -> StoredQueue { empty(holding(sender(false), Stage::Reserved(origin(source)), MOVE)) }
fn arrived_from(source: &str) -> StoredQueue { StoredQueue { former: BTreeMap::from([(origin(source), MOVE)]), ..holding(local(RECEIPTS), Stage::Arrived(origin(source)), LATER) } }
fn taken_over_from(former: &[&str]) -> StoredQueue { StoredQueue { former: former.iter().map(|former| (origin(former), MOVE)).collect(), ..serving() } }
fn empty(queue: StoredQueue) -> StoredQueue { StoredQueue { contents: BTreeSet::new(), ..queue } }
fn defined(definition: QueueDefinition) -> StoredQueue { StoredQueue { definition, ..serving() } }
fn set_back() -> StoredQueue { StoredQueue { route: Uuid::nil(), ..serving() } }
fn brought_back() -> StoredQueue { StoredQueue { former: BTreeMap::from([(origin("archive"), Uuid::nil())]), ..serving() } }

fn installation(database: &str, queue: Option<StoredQueue>) -> Installation {
    Installation { origin: origin(database), queues: queue.map(|queue| (RECEIPTS.to_owned(), queue)).into_iter().collect(), .. }
}

fn exchange<T>(answers: [Answer; 3], declared: &[(&'static str, QueueDefinition)], leaving: &[&'static str], ask: impl FnOnce(&Databases<'_, &'static str>) -> T) -> T {
    let read = ["archive", "mail", "shop"].into_iter().zip(answers).map(|(database, answer)| match answer {
        Holds(queue) => (database, Ok(Installed::Current(installation(database, Some(*queue))))),
        Nothing => (database, Ok(Installed::Current(installation(database, None)))),
        Silent { stores_it } => (database, Err(stores_it.then(|| RECEIPTS.to_owned()).into_iter().collect::<BTreeSet<_>>())),
    });
    let read = read.collect::<Vec<_>>();
    let readings = read.iter().map(|(database, installed)| (database, Reading { installed: installed.as_ref(), is_leaving: leaving.contains(database) }));
    ask(&Databases::new(readings, declared.iter().map(|(database, queue)| (database, [queue]))))
}

const fn moved(from: &'static &'static str, holder: &'static &'static str, obstacle: Option<Obstacle>) -> Transfer<'static, &'static str> {
    Transfer::Move { from, to: &"mail", senders: Vec::new(), holder, obstacle }
}

fn withheld(unread: &'static &'static str) -> Transfer<'static, &'static str> { Transfer::Withheld { unread: vec![unread] } }

// --- [TESTS] ---------------------------------------------------------------------------

#[rstest]
#[case::new_while_only_a_sender_knows_it(Nothing, Nothing, holds(sends_to("mail")), Transfer::New)]
#[case::new_while_a_database_without_it_is_silent(Silent { stores_it: false }, Nothing, Nothing, Transfer::New)]
#[case::settled_beside_an_empty_queue(holds(empty(serving())), holds(serving()), Nothing, Transfer::Settled)]
#[case::settled_beside_a_silent_former_home(Silent { stores_it: true }, holds(serving()), Nothing, Transfer::Settled)]
#[case::to_open_once_it_arrived(holds(frozen_for("mail")), holds(arrived_from("archive")), holds(sends_to("mail")), moved(&"archive", &"mail", None))]
#[case::reserved_for_a_source_that_a_failover_shows_empty(holds(empty(sends_to("shop"))), holds(reserved_from("archive")), holds(serving()), moved(&"archive", &"mail", None))]
#[case::frozen_again_for_a_target_that_is_gone(holds(frozen_for("vault")), holds(taken_over_from(&["archive", "vault"])), Nothing, moved(&"archive", &"mail", None))]
#[case::declared_anew_at_a_former_home(holds(serving()), holds(empty(taken_over_from(&["archive"]))), Nothing, moved(&"archive", &"archive", None))]
#[case::to_move_beside_a_silent_database_without_it(Silent { stores_it: false }, Nothing, holds(serving()), moved(&"shop", &"shop", None))]
#[case::to_move_beside_a_silent_former_home(Silent { stores_it: true }, holds(reserved_from("shop")), holds(frozen_for("mail")), moved(&"shop", &"shop", None))]
#[case::stored_as_another_kind(holds(defined(stream(RECEIPTS, StreamStorage::default()))), Nothing, Nothing, moved(&"archive", &"archive", Some(Obstacle::OtherKind)))]
#[case::over_records_that_a_failover_brought_back(holds(frozen_for("mail")), holds(brought_back()), Nothing, moved(&"archive", &"mail", Some(Obstacle::Taken)))]
#[case::set_back_beside_the_home_that_took_it_over(holds(set_back()), holds(empty(taken_over_from(&["archive"]))), Nothing, moved(&"archive", &"archive", Some(Obstacle::Rewound)))]
#[case::withheld_while_its_home_is_silent(holds(serving()), Silent { stores_it: false }, Nothing, withheld(&"mail"))]
#[case::withheld_while_a_store_is_silent(Silent { stores_it: true }, Nothing, holds(serving()), withheld(&"archive"))]
#[case::withheld_while_the_receiver_of_a_drained_sender_is_silent(Silent { stores_it: false }, Nothing, holds(empty(sends_to("archive"))), withheld(&"archive"))]
#[case::withheld_while_the_source_of_its_move_is_silent(Silent { stores_it: false }, holds(arrived_from("archive")), Nothing, withheld(&"archive"))]
#[case::divided(holds(empty(serving())), holds(serving()), holds(sends_to("archive")), Transfer::Divided { stores: vec![&"archive", &"mail"] })]
#[case::lost_with_a_receiver_that_was_made_again(Nothing, holds(empty(serving())), holds(sends_to("vault")), Transfer::Lost { senders: vec![&"shop"] })]
#[case::lost_with_a_receiver_beside_another_store(holds(serving()), Nothing, holds(sends_to("vault")), Transfer::Lost { senders: vec![&"shop"] })]
#[case::orphaned_by_a_source_that_is_gone(Nothing, holds(arrived_from("vault")), holds(sends_to("mail")), Transfer::Orphaned { database: &"mail" })]
#[case::orphaned_by_a_target_that_is_gone(Nothing, Nothing, holds(frozen_for("vault")), Transfer::Orphaned { database: &"shop" })]
fn a_queue_with_its_home_in_mail_is(#[case] archive: Answer, #[case] mail: Answer, #[case] shop: Answer, #[case] expected: Transfer<'static, &'static str>) {
    let answers = [archive, mail, shop];
    exchange(answers.clone(), &[], &[], |databases| assert_eq!(databases.transfer(RECEIPTS, false, &"mail"), expected, "{answers:?}"));
}

#[test]
fn a_move_names_the_senders_whose_messages_go_along_and_what_it_must_not_overwrite() {
    let empty_store = || holds(empty(serving()));
    let expected = |senders, obstacle| Transfer::Move { from: &"archive", to: &"mail", senders, holder: &"archive", obstacle };
    exchange([empty_store(), Nothing, holds(sends_to("archive"))], &[], &[], |databases| {
        assert_eq!(databases.transfer(RECEIPTS, false, &"mail"), expected(vec![&"shop"], None), "with a message on its way to an empty store");
    });
    exchange([holds(serving()), holds(StoredQueue { definition: sender(true), ..sends_to("archive") }), Nothing], &[], &[], |databases| {
        assert_eq!(databases.transfer(RECEIPTS, false, &"mail"), expected(Vec::new(), Some(Obstacle::Taken)), "over messages for a stream");
    });
}

#[rstest]
#[case::that_took_other_work_since(serving(), Obstacle::Taken)]
#[case::that_opened_before_a_failover_of_the_source(taken_over_from(&["archive"]), Obstacle::Arrived)]
fn a_frozen_home_never_opens_again_beside_a_target(#[case] target: StoredQueue, #[case] obstacle: Obstacle) {
    assert_eq!(Step::back(RECEIPTS, &installation("archive", Some(frozen_for("mail"))), &installation("mail", Some(target))), Err(obstacle));
}

#[rstest]
#[case::gives_its_contents_up_to_the_home_that_has_them(taken_over_from(&["archive"]), Step::Release(MOVE))]
#[case::moves_anew_to_one_that_only_sends_to_it_since(StoredQueue { former: taken_over_from(&["archive"]).former, ..sends_to("archive") }, Step::Reserve)]
fn a_frozen_home_from_an_archive(#[case] target: StoredQueue, #[case] next: Step) {
    assert_eq!(Step::next(RECEIPTS, false, &installation("archive", Some(frozen_for("mail"))), &installation("mail", Some(target))), Ok(next));
}

#[test]
fn a_sender_delivers_to_the_home_of_its_queue_and_a_queue_that_moves_stays_defined_where_it_is() {
    let declared = [("mail", local(RECEIPTS)), ("shop", sender(false))];
    exchange([Nothing, holds(serving()), Nothing], &declared, &[], |databases| {
        let receiver = Receiver { origin: origin("mail"), former: BTreeSet::new() };
        let addressed = QueueLocation::Remote { destination: Some("mail".to_owned()), receiver: Some(receiver), is_stream: false };
        assert_eq!(databases.definitions(&"shop"), [QueueDefinition { location: addressed, ..local(RECEIPTS) }]);
        assert_eq!((databases.destinations(&"shop"), databases.senders(&"mail").collect::<Vec<_>>()), ([&"mail"].into(), vec![&"shop"]));
        assert_eq!((databases.receives(&"mail"), databases.receives(&"shop")), (true, false));
    });
    exchange([holds(serving()), Nothing, Nothing], &declared, &[], |databases| {
        assert_eq!((databases.definitions(&"archive"), databases.definitions(&"mail")), (vec![local(RECEIPTS)], Vec::new()));
    });
}

#[rstest]
#[case::while_its_queue_has_to_move(holds(serving()), Nothing, &["archive"], &[])]
#[case::while_another_one_is_silent(Nothing, Silent { stores_it: false }, &["archive"], &[])]
#[case::until_its_queue_has_left(holds(StoredQueue { is_retired: true, ..empty(sends_to("mail")) }), holds(taken_over_from(&["archive"])), &[], &["archive"])]
fn a_leaving_database_is_awaited(#[case] archive: Answer, #[case] mail: Answer, #[case] awaited: &[&'static str], #[case] drained: &[&'static str]) {
    exchange([archive, mail, Nothing], &[("mail", local(RECEIPTS))], &["archive"], |databases| {
        assert_eq!((databases.awaited(), databases.drained()), (awaited.iter().collect(), drained.iter().collect()));
    });
}
