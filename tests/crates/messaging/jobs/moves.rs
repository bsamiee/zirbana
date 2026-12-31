use std::collections::{BTreeMap, BTreeSet};

use rstest::rstest;
use uuid::Uuid;
use zirbana_jobs::PositiveDuration;
use zirbana_jobs::postgres::moves::{Obstacle, Step};
use zirbana_jobs::postgres::schema::{Contents, Installation, OpenMove, QueueDefinition, QueueLocation, QueueStorage, Receiver, StoredQueue, StreamStorage};

// --- [FIXTURES] ------------------------------------------------------------------------

const ORDERS: &str = "orders";
const SOURCE: Uuid = Uuid::from_u128(1);
const TARGET: Uuid = Uuid::from_u128(2);
const THIRD: Uuid = Uuid::from_u128(3);
const MOVE: Uuid = Uuid::from_u128(4);
const FORMER: Uuid = Uuid::from_u128(5);

const STORAGE: QueueStorage = QueueStorage { retention: PositiveDuration::week(), stream: None };
const HOME: QueueLocation = QueueLocation::Local(STORAGE);
const SENDER: QueueLocation = QueueLocation::Remote { destination: None, receiver: None, is_stream: false };
const STORED: Place = (HOME, None);
const CLOSING: Place = (HOME, Some(OpenMove::Departing { id: MOVE, target: TARGET }));
const FROZEN: Place = frozen(MOVE, TARGET);
const RESERVED: Place = reserved(SOURCE);
const COPIED: Place = copied(SOURCE);
const UNMET: Place = (SENDER, None);

type Place = (QueueLocation, Option<OpenMove>);

const fn frozen(id: Uuid, target: Uuid) -> Place { (SENDER, Some(OpenMove::Departing { id, target })) }

const fn reserved(source: Uuid) -> Place { (SENDER, Some(OpenMove::Arriving { id: MOVE, source })) }

const fn copied(source: Uuid) -> Place { (HOME, Some(OpenMove::Arriving { id: MOVE, source })) }

const fn sends_to(origin: Uuid) -> Place { (QueueLocation::Remote { destination: None, receiver: Some(Receiver { origin, former: BTreeSet::new() }), is_stream: false }, None) }

fn holding((location, moving): Place, contents: &[Contents]) -> StoredQueue {
    let definition = QueueDefinition { name: ORDERS.to_owned(), address: None, senders: Vec::new(), location };
    StoredQueue { definition, moving, former: BTreeMap::new(), route: Uuid::nil(), is_retired: false, contents: contents.iter().copied().collect() }
}

fn taken_over(place: Place, moves: &[(Uuid, Uuid)]) -> StoredQueue { StoredQueue { former: moves.iter().copied().collect(), ..holding(place, &[Contents::Work, Contents::Records]) } }

fn full(place: Place) -> StoredQueue { holding(place, &[Contents::Work, Contents::Records]) }

fn empty(place: Place) -> StoredQueue { holding(place, &[]) }

fn installation(origin: Uuid, queue: Option<StoredQueue>) -> Installation {
    Installation { origin, queues: queue.map(|queue| (ORDERS.to_owned(), queue)).into_iter().collect(), ..Installation::default() }
}

// --- [TESTS] ---------------------------------------------------------------------------

#[rstest]
#[case::to_a_database_that_never_had_it(full(STORED), _, Ok(Step::Reserve))]
#[case::to_an_empty_declaration(full(STORED), empty(STORED), Ok(Step::Reserve))]
#[case::to_a_former_sender_with_messages(full(STORED), full(sends_to(SOURCE)), Ok(Step::Reserve))]
#[case::to_a_sender_that_met_no_receiver(full(STORED), full(UNMET), Ok(Step::Reserve))]
#[case::to_a_sender_of_an_earlier_home(taken_over(STORED, &[(THIRD, FORMER)]), full(sends_to(THIRD)), Ok(Step::Reserve))]
#[case::over_records_of_the_target(full(STORED), full(STORED), Err(Obstacle::Taken))]
#[case::over_messages_for_a_third_database(full(STORED), full(sends_to(THIRD)), Err(Obstacle::Taken))]
#[case::reserved(full(STORED), full(RESERVED), Ok(Step::Freeze(MOVE)))]
#[case::reserved_from_another_source(full(STORED), full(reserved(THIRD)), Err(Obstacle::Unfinished))]
#[case::closing(full(CLOSING), full(RESERVED), Ok(Step::Freeze(MOVE)))]
#[case::closing_without_a_reservation(full(CLOSING), _, Ok(Step::Reserve))]
#[case::frozen(full(FROZEN), full(RESERVED), Ok(Step::Copy(MOVE)))]
#[case::frozen_for_a_reservation_given_up_since(full(frozen(FORMER, TARGET)), full(RESERVED), Ok(Step::Freeze(MOVE)))]
#[case::frozen_without_a_reservation(full(FROZEN), _, Ok(Step::Reserve))]
#[case::frozen_for_another_target(full(frozen(MOVE, THIRD)), _, Err(Obstacle::Unfinished))]
#[case::copied(full(FROZEN), taken_over(COPIED, &[(SOURCE, MOVE)]), Ok(Step::Release(MOVE)))]
#[case::frozen_again_by_a_failover_after_the_target_opened(full(FROZEN), taken_over(STORED, &[(SOURCE, MOVE)]), Ok(Step::Release(MOVE)))]
#[case::frozen_again_by_a_failover_after_the_target_passed_it_on(full(FROZEN), taken_over(sends_to(THIRD), &[(SOURCE, MOVE)]), Ok(Step::Release(MOVE)))]
#[case::frozen_for_the_next_move_to_a_former_home(full(FROZEN), taken_over(STORED, &[(SOURCE, FORMER)]), Err(Obstacle::Taken))]
#[case::stored_beside_its_copy(full(STORED), taken_over(COPIED, &[(SOURCE, MOVE)]), Err(Obstacle::Rewound))]
#[case::released(empty(sends_to(TARGET)), full(COPIED), Ok(Step::Open(MOVE)))]
#[case::released_and_dropped(_, full(COPIED), Ok(Step::Open(MOVE)))]
#[case::reserved_for_a_source_that_passed_it_on(empty(sends_to(THIRD)), full(RESERVED), Ok(Step::Withdraw(MOVE)))]
#[case::released_and_reserved_for_the_way_back(full(reserved(TARGET)), full(COPIED), Ok(Step::Open(MOVE)))]
#[case::copied_from_another_source(empty(sends_to(TARGET)), full(copied(THIRD)), Err(Obstacle::NotStored))]
#[case::open(empty(sends_to(TARGET)), taken_over(STORED, &[(SOURCE, MOVE)]), Ok(Step::Settled))]
#[case::stored_where_it_sends_to(empty(sends_to(TARGET)), full(STORED), Err(Obstacle::NotStored))]
#[case::stored_in_a_third_database(empty(sends_to(THIRD)), full(STORED), Err(Obstacle::NotStored))]
#[case::stored_nowhere(_, _, Err(Obstacle::NotStored))]
fn the_next_step_follows_from_what_both_databases_hold(#[case(opt)] source: Option<StoredQueue>, #[case(opt)] target: Option<StoredQueue>, #[case] next: Result<Step, Obstacle>) {
    assert_eq!(Step::next(ORDERS, &installation(SOURCE, source), &installation(TARGET, target)), next);
}

#[rstest]
#[case::reserved(full(STORED), full(RESERVED), Ok(Step::Withdraw(MOVE)))]
#[case::frozen(full(FROZEN), full(RESERVED), Ok(Step::Withdraw(MOVE)))]
#[case::withdrawn(full(FROZEN), _, Ok(Step::Thaw(MOVE)))]
#[case::withdrawn_while_it_closed(full(CLOSING), _, Ok(Step::Thaw(MOVE)))]
#[case::withdrawn_and_used_since(full(FROZEN), full(STORED), Err(Obstacle::Taken))]
#[case::copied(full(FROZEN), taken_over(COPIED, &[(SOURCE, MOVE)]), Err(Obstacle::Arrived))]
#[case::open_before_a_failover_of_the_source(full(FROZEN), taken_over(STORED, &[(SOURCE, MOVE)]), Err(Obstacle::Arrived))]
#[case::a_reservation_from_another_source(full(STORED), full(reserved(THIRD)), Ok(Step::Settled))]
#[case::nothing_begun(full(STORED), _, Ok(Step::Settled))]
fn a_move_is_given_up_at_the_target_first_and_never_after_its_contents_arrived(
    #[case(opt)] source: Option<StoredQueue>,
    #[case(opt)] target: Option<StoredQueue>,
    #[case] next: Result<Step, Obstacle>,
) {
    assert_eq!(Step::back(ORDERS, &installation(SOURCE, source), &installation(TARGET, target)), next);
}

#[rstest]
#[case::with_schedules(&[Contents::Schedules], Err(Obstacle::SchedulesOff))]
#[case::without(&[Contents::Work], Ok(Step::Reserve))]
fn schedules_never_stop_silently_at_a_target_that_runs_none(#[case] contents: &[Contents], #[case] next: Result<Step, Obstacle>) {
    let target = Installation { runs_schedules: false, ..installation(TARGET, None) };
    assert_eq!(Step::next(ORDERS, &installation(SOURCE, Some(holding(STORED, contents))), &target), next);
}

#[test]
fn a_sender_of_the_other_kind_keeps_its_messages() {
    let records = holding((QueueLocation::Local(QueueStorage { stream: Some(StreamStorage::default()), ..STORAGE }), None), &[Contents::Records]);
    let next = Step::next(ORDERS, &installation(SOURCE, Some(records)), &installation(TARGET, Some(full(sends_to(SOURCE)))));
    assert_eq!(next, Err(Obstacle::Taken), "a stream over the outbox of a queue");
}
