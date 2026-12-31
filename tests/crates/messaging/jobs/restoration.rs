use std::collections::{BTreeMap, BTreeSet};

use proptest::collection::btree_set;
use proptest::{prop_assert_eq, property_test};
use rstest::rstest;
use uuid::Uuid;
use zirbana_jobs::postgres::restoration::{Conflict, Outgoing, Participant, Receipts, RelayProgress, conflicts};

// --- [FIXTURES] ------------------------------------------------------------------------

const MAIL: &str = "mail";
const SHOP: Uuid = Uuid::from_u128(1);
const POST: Uuid = Uuid::from_u128(2);
const OFFICE: Uuid = Uuid::from_u128(3);

fn progress(origin: Uuid) -> RelayProgress { RelayProgress { origin, stored: BTreeMap::new(), frozen: BTreeSet::new(), incoming: BTreeMap::new(), outgoing: BTreeMap::new() } }

fn storing(origin: Uuid) -> RelayProgress { RelayProgress { stored: BTreeMap::from([(MAIL.to_owned(), BTreeSet::new())]), ..progress(origin) } }

fn sending(receiver: Uuid, sent: Outgoing) -> RelayProgress { RelayProgress { outgoing: BTreeMap::from([(MAIL.to_owned(), Outgoing { receiver: Some(receiver), ..sent })]), ..progress(SHOP) } }

fn receiving(origin: Uuid, receipts: Receipts) -> RelayProgress { RelayProgress { incoming: BTreeMap::from([(SHOP, BTreeMap::from([(MAIL.to_owned(), receipts)]))]), ..storing(origin) } }

fn received(accepted: i64, positions: &[[i64; 2]]) -> Receipts { Receipts { accepted, pruned: 0, positions: positions.iter().map(|&[first, last]| first..=last).collect() } }

fn sent(positions: &[[i64; 2]]) -> Outgoing { Outgoing { positions: positions.iter().map(|&[first, last]| first..=last).collect(), ..Outgoing::default() } }

fn homes(home: &'static str) -> BTreeMap<String, &'static str> { BTreeMap::from([(MAIL.to_owned(), home)]) }

fn restored<'copy>(former: &RelayProgress, copy: &'copy RelayProgress) -> Participant<'copy> { Participant::Restored { former: Some(former.clone()), copy: Some(copy) } }

// --- [TESTS] ---------------------------------------------------------------------------

// --- [MESSAGES]

#[rstest]
#[case::its_sender_still_has_them(Outgoing { pruned: 1, pruned_accepted: 10, ..sent(&[[2, 3]]) }, &[])]
#[case::its_sender_deleted_one(Outgoing { pruned: 2, pruned_accepted: 20, ..sent(&[[3, 3]]) }, &[("post", Conflict::Lost { queue: MAIL, sender: &"shop" })])]
fn a_receiver_goes_back_as_far_as_its_senders_can_send_again(#[case] outgoing: Outgoing, #[case] expected: &[(&str, Conflict<'_, &str>)]) {
    let (former, copy) = (receiving(POST, received(30, &[[1, 3]])), receiving(POST, received(10, &[[1, 1]])));
    let databases = BTreeMap::from([("shop", Participant::Serving(sending(POST, outgoing))), ("post", restored(&former, &copy))]);
    assert_eq!(conflicts(&databases, &homes("post")).into_iter().map(|(key, conflict)| (*key, conflict)).collect::<Vec<_>>(), expected);
}

#[test]
fn a_receiver_judges_each_queue_by_what_it_accepted_for_that_queue() {
    const TEXTS: &str = "texts";
    let mut copy = receiving(POST, received(10, &[[1, 1]]));
    copy.incoming.entry(SHOP).or_default().insert(TEXTS.to_owned(), received(30, &[[4, 4]]));
    copy.stored.insert(TEXTS.to_owned(), BTreeSet::new());
    let mut shop = sending(POST, Outgoing { pruned: 2, pruned_accepted: 20, ..Outgoing::default() });
    shop.outgoing.insert(TEXTS.to_owned(), Outgoing { receiver: Some(POST), pruned: 4, pruned_accepted: 30, ..Outgoing::default() });
    let databases = BTreeMap::from([("shop", Participant::Serving(shop)), ("post", restored(&copy, &copy))]);
    let homes = [MAIL, TEXTS].map(|queue| (queue.to_owned(), "post")).into();
    assert_eq!(conflicts(&databases, &homes), [(&"post", Conflict::Lost { queue: MAIL, sender: &"shop" })]);
}

#[test]
fn a_receiver_that_got_its_queue_back_answers_for_what_its_senders_sent_to_the_home_in_between() {
    let archive = receiving(POST, received(10, &[[1, 1]]));
    let current = RelayProgress { stored: BTreeMap::from([(MAIL.to_owned(), BTreeSet::from([OFFICE]))]), ..receiving(POST, received(30, &[[1, 3]])) };
    let shop = sending(OFFICE, Outgoing { pruned: 2, pruned_accepted: 20, ..sent(&[[3, 3]]) });
    let databases = BTreeMap::from([("shop", Participant::Serving(shop)), ("post", restored(&current, &archive))]);
    assert_eq!(conflicts(&databases, &homes("post")), [(&"post", Conflict::Lost { queue: MAIL, sender: &"shop" })]);
}

#[test]
fn a_sender_must_not_send_again_what_its_receiver_forgot() {
    let (former, copy) = (sending(POST, Outgoing { pruned: 4, ..Outgoing::default() }), sending(POST, Outgoing { pending: Some(3), ..sent(&[[1, 4]]) }));
    let post = receiving(POST, Receipts { pruned: 4, ..received(40, &[]) });
    let databases = BTreeMap::from([("shop", restored(&former, &copy)), ("post", Participant::Serving(post))]);
    assert_eq!(conflicts(&databases, &homes("post")), [(&"shop", Conflict::Unrecognized { queue: MAIL, receiver: &"post" })]);
}

#[property_test]
fn a_receiver_names_exactly_the_messages_its_restored_sender_never_sent(
    #[strategy = btree_set(1_i64..40, 0..30)] accepted: BTreeSet<i64>,
    #[strategy = btree_set(1_i64..40, 0..30)] held: BTreeSet<i64>,
    #[strategy = 0_i64..20] pruned: i64,
) {
    let spans = |positions: &BTreeSet<i64>| positions.iter().map(|&position| [position, position]).collect::<Vec<_>>();
    let copy = sending(POST, Outgoing { pruned, ..sent(&spans(&held.iter().copied().filter(|&position| position > pruned).collect())) });
    let post = receiving(POST, received(1, &spans(&accepted)));
    let databases = BTreeMap::from([("shop", restored(&copy, &copy)), ("post", Participant::Serving(post))]);
    let homes = homes("post");
    let unsent = conflicts(&databases, &homes).into_iter().flat_map(|(_, conflict)| match conflict {
        Conflict::Unsent { positions, .. } => positions.into_iter().flatten().collect::<Vec<_>>(),
        _ => Vec::new(),
    });
    let expected = accepted.iter().copied().filter(|position| *position > pruned && !held.contains(position));
    prop_assert_eq!(unsent.collect::<Vec<_>>(), expected.collect::<Vec<_>>(), "accepted {:?}, held {:?} beyond {}", &accepted, &held, pruned);
}

// --- [HOMES]

#[test]
fn an_archive_from_before_a_move_brings_no_second_home_back() {
    let (former, copy) = (progress(POST), storing(POST));
    let databases = BTreeMap::from([("post", restored(&former, &copy)), ("office", Participant::Serving(storing(OFFICE)))]);
    let expected = [(&"post", Conflict::Elsewhere { queue: MAIL, home: &"office" })];
    assert_eq!(conflicts(&databases, &homes("office")), expected);
    assert_eq!(conflicts(&databases, &homes("post")), expected, "a declaration that no move has followed yet");
    let lost = BTreeMap::from([("post", Participant::Restored { former: None, copy: Some(&copy) })]);
    assert_eq!(conflicts(&lost, &homes("office")), expected, "while nobody can read either serving database");
}

#[test]
fn an_archive_from_before_the_arrival_of_a_queue_is_refused_at_its_new_home() {
    let (former, copy) = (storing(OFFICE), progress(OFFICE));
    let shop = sending(OFFICE, sent(&[[1, 1]]));
    let expected = [(&"office", Conflict::Missing { queue: MAIL })];
    let serving = BTreeMap::from([("office", restored(&former, &copy)), ("shop", Participant::Serving(shop.clone()))]);
    assert_eq!(conflicts(&serving, &homes("office")), expected);
    let lost = BTreeMap::from([("office", Participant::Restored { former: None, copy: Some(&copy) }), ("shop", Participant::Serving(shop))]);
    assert_eq!(conflicts(&lost, &homes("office")), expected, "known from its sender alone");
}

// --- [UNREAD]

#[test]
fn a_restore_waits_for_every_database_it_exchanged_messages_with() {
    let (former, copy) = (receiving(POST, received(30, &[[1, 3]])), receiving(POST, received(10, &[[1, 1]])));
    let receiver = BTreeMap::from([("post", restored(&former, &copy))]);
    assert_eq!(conflicts(&receiver, &homes("post")), [(&"post", Conflict::UnreadSender { sender: SHOP })]);
    let shop = sending(POST, sent(&[[1, 1]]));
    let sender = BTreeMap::from([("shop", restored(&shop, &shop))]);
    assert_eq!(conflicts(&sender, &BTreeMap::<&str, _>::new()), [(&"shop", Conflict::UnreadReceiver { queue: MAIL })]);
    let beside = BTreeMap::from([("shop", restored(&shop, &shop)), ("former", Participant::Serving(progress(POST)))]);
    assert_eq!(conflicts(&beside, &homes("office")), [(&"shop", Conflict::UnreadReceiver { queue: MAIL })], "a former home answers for no receipt of the silent one");
}
