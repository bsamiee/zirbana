use std::collections::{BTreeMap, BTreeSet};

use proptest::collection::btree_set;
use proptest::{prop_assert_eq, property_test};
use rstest::rstest;
use uuid::Uuid;
use zirbana_jobs::postgres::restoration::{Conflict, Outgoing, Participant, Receipts, RelayProgress, conflicts};

use self::Database::{Restored, Serving};

// --- [VALUES] --------------------------------------------------------------------------

const MAIL: &str = "mail";
const TEXTS: &str = "texts";
const SHOP: Uuid = Uuid::from_u128(1);
const POST: Uuid = Uuid::from_u128(2);
const OFFICE: Uuid = Uuid::from_u128(3);

// --- [TYPES] ---------------------------------------------------------------------------

#[derive(Debug)]
enum Database {
    Serving(RelayProgress),
    Restored { former: Option<RelayProgress>, copy: RelayProgress },
}

impl Database {
    fn participant(&self) -> Participant<'_> {
        match self {
            Serving(progress) => Participant::Serving(progress.clone()),
            Restored { former, copy } => Participant::Restored { former: former.clone(), copy: Some(copy) },
        }
    }
}

// --- [FIXTURES] ------------------------------------------------------------------------

fn progress(origin: Uuid) -> RelayProgress { RelayProgress { origin, stored: BTreeMap::new(), frozen: BTreeSet::new(), incoming: BTreeMap::new(), outgoing: BTreeMap::new() } }
fn storing(origin: Uuid) -> RelayProgress { RelayProgress { stored: BTreeMap::from([(MAIL.to_owned(), BTreeSet::new())]), ..progress(origin) } }
fn sending(receiver: Uuid, sent: Outgoing) -> RelayProgress { RelayProgress { outgoing: BTreeMap::from([(MAIL.to_owned(), Outgoing { receiver: Some(receiver), ..sent })]), ..progress(SHOP) } }
fn receiving(receipts: Receipts) -> RelayProgress { RelayProgress { incoming: BTreeMap::from([(SHOP, BTreeMap::from([(MAIL.to_owned(), receipts)]))]), ..storing(POST) } }
fn received(accepted: i64, positions: &[[i64; 2]]) -> Receipts { Receipts { accepted, pruned: 0, positions: positions.iter().map(|&[first, last]| first..=last).collect() } }

fn sent(pruned: i64, positions: &[[i64; 2]]) -> Outgoing {
    Outgoing { pruned, pruned_accepted: pruned * 10, positions: positions.iter().map(|&[first, last]| first..=last).collect(), ..Outgoing::default() }
}

fn restored(former: RelayProgress, copy: RelayProgress) -> Database { Restored { former: Some(former), copy } }
fn behind() -> Database { restored(receiving(received(30, &[[1, 3]])), receiving(received(10, &[[1, 1]]))) }

fn behind_in_mail_alone() -> Database {
    let mut progress = receiving(received(10, &[[1, 1]]));
    progress.incoming.entry(SHOP).or_default().insert(TEXTS.to_owned(), received(30, &[[4, 4]]));
    progress.stored.insert(TEXTS.to_owned(), BTreeSet::new());
    restored(progress.clone(), progress)
}

fn sending_both() -> RelayProgress {
    let mut progress = sending(POST, sent(2, &[]));
    progress.outgoing.insert(TEXTS.to_owned(), Outgoing { receiver: Some(POST), pruned: 4, pruned_accepted: 30, ..Outgoing::default() });
    progress
}

fn got_back_from_office() -> Database {
    let current = RelayProgress { stored: BTreeMap::from([(MAIL.to_owned(), BTreeSet::from([OFFICE]))]), ..receiving(received(30, &[[1, 3]])) };
    restored(current, receiving(received(10, &[[1, 1]])))
}

fn forgetful() -> Database { Serving(receiving(Receipts { pruned: 4, ..received(40, &[]) })) }
fn about_to_repeat() -> Database { restored(sending(POST, sent(4, &[])), sending(POST, Outgoing { pending: Some(3), ..sent(0, &[[1, 4]]) })) }

fn unchanged() -> Database {
    let shop = sending(POST, sent(0, &[[1, 1]]));
    restored(shop.clone(), shop)
}

const fn lost() -> (&'static str, Conflict<'static, &'static str>) { ("post", Conflict::Lost { queue: MAIL, sender: &"shop" }) }
const fn elsewhere() -> (&'static str, Conflict<'static, &'static str>) { ("post", Conflict::Elsewhere { queue: MAIL, home: &"office" }) }
const fn missing() -> (&'static str, Conflict<'static, &'static str>) { ("office", Conflict::Missing { queue: MAIL }) }

// --- [TESTS] ---------------------------------------------------------------------------

#[rstest]
#[case::nothing_that_its_sender_can_send_again(vec![("post", behind()), ("shop", Serving(sending(POST, sent(1, &[[2, 3]]))))], "post", None)]
#[case::what_its_sender_deleted(vec![("post", behind()), ("shop", Serving(sending(POST, sent(2, &[[3, 3]]))))], "post", Some(lost()))]
#[case::one_queue_by_its_own_receipts(vec![("post", behind_in_mail_alone()), ("shop", Serving(sending_both()))], "post", Some(lost()))]
#[case::what_went_to_the_home_in_between(vec![("post", got_back_from_office()), ("shop", Serving(sending(OFFICE, sent(2, &[[3, 3]]))))], "post", Some(lost()))]
#[case::that_its_receiver_forgot(vec![("post", forgetful()), ("shop", about_to_repeat())], "post", Some(("shop", Conflict::Unrecognized { queue: MAIL, receiver: &"post" })))]
#[case::a_queue_that_moved(vec![("office", Serving(storing(OFFICE))), ("post", restored(progress(POST), storing(POST)))], "office", Some(elsewhere()))]
#[case::a_queue_that_moved_before_its_declaration(vec![("office", Serving(storing(OFFICE))), ("post", restored(progress(POST), storing(POST)))], "post", Some(elsewhere()))]
#[case::a_queue_that_moved_from_a_lost_database(vec![("post", Restored { former: None, copy: storing(POST) })], "office", Some(elsewhere()))]
#[case::the_arrival_of_a_queue(vec![("office", restored(storing(OFFICE), progress(OFFICE)))], "office", Some(missing()))]
#[case::the_arrival_in_a_lost_database(vec![("office", Restored { former: None, copy: progress(OFFICE) }), ("shop", Serving(sending(OFFICE, sent(0, &[[1, 1]]))))], "office", Some(missing()))]
#[case::the_messages_of_a_silent_sender(vec![("post", behind())], "post", Some(("post", Conflict::UnreadSender { sender: SHOP })))]
#[case::the_receipts_of_a_silent_receiver(vec![("former", Serving(progress(POST))), ("shop", unchanged())], "office", Some(("shop", Conflict::UnreadReceiver { queue: MAIL })))]
fn an_archive_misses(#[case] databases: Vec<(&'static str, Database)>, #[case] home: &'static str, #[case] expected: Option<(&'static str, Conflict<'static, &'static str>)>) {
    let participants = databases.iter().map(|(key, database)| (*key, database.participant())).collect::<BTreeMap<_, _>>();
    let homes = [MAIL, TEXTS].map(|queue| (queue.to_owned(), home)).into();
    assert_eq!(conflicts(&participants, &homes).into_iter().map(|(key, conflict)| (*key, conflict)).collect::<Vec<_>>(), expected.into_iter().collect::<Vec<_>>(), "{databases:?}");
}

#[property_test]
fn a_receiver_names_exactly_the_messages_its_restored_sender_never_sent(
    #[strategy = btree_set(1_i64..40, 0..30)] accepted: BTreeSet<i64>,
    #[strategy = btree_set(1_i64..40, 0..30)] held: BTreeSet<i64>,
    #[strategy = 0_i64..20] pruned: i64,
) {
    let spans = |positions: &BTreeSet<i64>| positions.iter().map(|&position| [position, position]).collect::<Vec<_>>();
    let copy = sending(POST, sent(pruned, &spans(&held.iter().copied().filter(|&position| position > pruned).collect())));
    let databases = BTreeMap::from([("post", Participant::Serving(receiving(received(1, &spans(&accepted))))), ("shop", Participant::Restored { former: Some(copy.clone()), copy: Some(&copy) })]);
    let homes = BTreeMap::from([(MAIL.to_owned(), "post")]);
    let unsent =
        conflicts(&databases, &homes).into_iter().flat_map(|(_, conflict)| if let Conflict::Unsent { positions, .. } = conflict { positions.into_iter().flatten().collect() } else { Vec::new() });
    let expected = accepted.iter().copied().filter(|position| *position > pruned && !held.contains(position));
    prop_assert_eq!(unsent.collect::<Vec<_>>(), expected.collect::<Vec<_>>(), "accepted {:?}, held {:?} beyond {}", &accepted, &held, pruned);
}
