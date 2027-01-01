use core::iter;
use std::collections::{BTreeMap, BTreeSet};

use proptest::collection::btree_set;
use proptest::{prop_assert_eq, property_test};
use rstest::rstest;
use uuid::Uuid;
use zirbana_jobs::postgres::restoration::{Conflict, Outgoing, Receipts, RelayProgress, Replacement, conflicts};

// --- [VALUES] --------------------------------------------------------------------------

const MAIL: &str = "mail";
const TEXTS: &str = "texts";
const SHOP: Uuid = Uuid::from_u128(1);
const POST: Uuid = Uuid::from_u128(2);
const OFFICE: Uuid = Uuid::from_u128(3);

// --- [FIXTURES] ------------------------------------------------------------------------

fn progress(origin: Uuid) -> RelayProgress { RelayProgress { origin, stored: BTreeMap::new(), frozen: BTreeSet::new(), incoming: BTreeMap::new(), outgoing: BTreeMap::new() } }
fn storing(origin: Uuid) -> RelayProgress { RelayProgress { stored: BTreeMap::from([(MAIL.to_owned(), BTreeSet::new())]), ..progress(origin) } }
fn sending(receiver: Uuid, sent: Outgoing) -> RelayProgress { RelayProgress { outgoing: BTreeMap::from([(MAIL.to_owned(), Outgoing { receiver: Some(receiver), ..sent })]), ..progress(SHOP) } }
fn receiving(receipts: Receipts) -> RelayProgress { RelayProgress { incoming: BTreeMap::from([(SHOP, BTreeMap::from([(MAIL.to_owned(), receipts)]))]), ..storing(POST) } }
fn received(accepted: i64, positions: &[[i64; 2]]) -> Receipts { Receipts { accepted, pruned: 0, positions: positions.iter().map(|&[first, last]| first..=last).collect() } }

fn sent(pruned: i64, positions: &[[i64; 2]]) -> Outgoing {
    Outgoing { pruned, pruned_accepted: pruned * 10, positions: positions.iter().map(|&[first, last]| first..=last).collect(), ..Outgoing::default() }
}

fn restored(before: RelayProgress, after: RelayProgress) -> Replacement { Replacement { before: Some(before), after: Some(after) } }
fn lost_with_archive(after: RelayProgress) -> Replacement { Replacement { before: None, after: Some(after) } }
fn behind() -> Replacement { restored(receiving(received(30, &[[1, 3]])), receiving(received(10, &[[1, 1]]))) }

fn behind_in_mail_alone() -> Replacement {
    let with_texts = |mut progress: RelayProgress| {
        progress.incoming.entry(SHOP).or_default().insert(TEXTS.to_owned(), received(30, &[[4, 4]]));
        progress.stored.insert(TEXTS.to_owned(), BTreeSet::new());
        progress
    };
    let Replacement { before, after } = behind();
    Replacement { before: before.map(with_texts), after: after.map(with_texts) }
}

fn sending_both() -> RelayProgress {
    let mut progress = sending(POST, sent(2, &[]));
    progress.outgoing.insert(TEXTS.to_owned(), Outgoing { receiver: Some(POST), pruned: 4, pruned_accepted: 30, ..Outgoing::default() });
    progress
}

fn back_from_office(progress: RelayProgress) -> RelayProgress { RelayProgress { stored: BTreeMap::from([(MAIL.to_owned(), BTreeSet::from([OFFICE]))]), ..progress } }
fn behind_since_its_return() -> Replacement { restored(back_from_office(receiving(received(30, &[[1, 3]]))), back_from_office(receiving(received(10, &[[1, 1]])))) }

fn forgetful() -> RelayProgress { receiving(Receipts { pruned: 4, ..received(40, &[]) }) }
fn about_to_repeat() -> Replacement { restored(sending(POST, sent(4, &[])), sending(POST, Outgoing { pending: Some(3), ..sent(0, &[[1, 4]]) })) }
fn behind_in_sends() -> Replacement { restored(sending(POST, sent(0, &[[1, 2]])), sending(POST, sent(0, &[[1, 1]]))) }
fn level_in_sends() -> Replacement { restored(sending(POST, sent(0, &[[1, 1]])), sending(POST, sent(0, &[[1, 1]]))) }

const fn lost() -> (&'static str, Conflict<'static, &'static str>) { ("post", Conflict::Lost { queue: MAIL, sender: &"shop" }) }
const fn elsewhere() -> (&'static str, Conflict<'static, &'static str>) { ("post", Conflict::Elsewhere { queue: MAIL, home: &"office" }) }
const fn missing() -> (&'static str, Conflict<'static, &'static str>) { ("office", Conflict::Missing { queue: MAIL }) }
fn accepted_beyond() -> (&'static str, Conflict<'static, &'static str>) { ("shop", Conflict::Unsent { queue: MAIL, receiver: &"post", positions: iter::once(2..=2).collect() }) }

// --- [TESTS] ---------------------------------------------------------------------------

#[rstest]
#[case::nothing_that_its_sender_can_send_again(("post", behind()), Some(("shop", sending(POST, sent(1, &[[2, 3]])))), "post", None)]
#[case::what_its_sender_deleted(("post", behind()), Some(("shop", sending(POST, sent(2, &[[3, 3]])))), "post", Some(lost()))]
#[case::one_queue_by_its_own_receipts(("post", behind_in_mail_alone()), Some(("shop", sending_both())), "post", Some(lost()))]
#[case::what_went_to_the_home_in_between(("post", behind_since_its_return()), Some(("shop", sending(OFFICE, sent(2, &[[3, 3]])))), "post", Some(lost()))]
#[case::that_its_receiver_forgot(("shop", about_to_repeat()), Some(("post", forgetful())), "post", Some(("shop", Conflict::Unrecognized { queue: MAIL, receiver: &"post" })))]
#[case::a_queue_that_moved(("post", restored(progress(POST), storing(POST))), Some(("office", storing(OFFICE))), "office", Some(elsewhere()))]
#[case::a_queue_that_moved_before_its_declaration(("post", restored(progress(POST), storing(POST))), Some(("office", storing(OFFICE))), "post", Some(elsewhere()))]
#[case::a_queue_that_moved_from_a_lost_database(("post", lost_with_archive(storing(POST))), None, "office", Some(elsewhere()))]
#[case::the_arrival_of_a_queue(("office", restored(storing(OFFICE), progress(OFFICE))), None, "office", Some(missing()))]
#[case::the_return_of_a_queue(("post", restored(back_from_office(storing(POST)), storing(POST))), None, "post", Some(("post", Conflict::Missing { queue: MAIL })))]
#[case::the_arrival_in_a_lost_database(("office", lost_with_archive(progress(OFFICE))), Some(("shop", sending(OFFICE, sent(0, &[[1, 1]])))), "office", Some(missing()))]
#[case::the_messages_of_a_silent_sender(("post", behind()), None, "post", Some(("post", Conflict::UnreadSender { sender: SHOP })))]
#[case::the_receipts_of_a_silent_receiver(("shop", behind_in_sends()), Some(("former", progress(POST))), "office", Some(("shop", Conflict::UnreadReceiver { queue: MAIL })))]
#[case::what_it_sent_after_it_was_read(("shop", level_in_sends()), Some(("post", receiving(received(20, &[[1, 2]])))), "post", Some(accepted_beyond()))]
fn an_archive_misses(
    #[case] replaced: (&'static str, Replacement),
    #[case] serving: Option<(&'static str, RelayProgress)>,
    #[case] home: &'static str,
    #[case] expected: Option<(&'static str, Conflict<'static, &'static str>)>,
) {
    let (replaced, serving) = (BTreeMap::from([replaced]), serving.into_iter().collect::<BTreeMap<_, _>>());
    let homes = BTreeMap::from([MAIL, TEXTS].map(|queue| (queue, home)));
    let conflicts = conflicts(&replaced, &serving, &homes).into_iter().map(|(key, conflict)| (*key, conflict)).collect::<Vec<_>>();
    assert_eq!(conflicts, expected.into_iter().collect::<Vec<_>>(), "{replaced:?} beside {serving:?}");
}

#[property_test]
fn a_receiver_names_exactly_the_messages_its_restored_sender_never_sent(
    #[strategy = btree_set(1_i64..40, 0..30)] accepted: BTreeSet<i64>,
    #[strategy = btree_set(1_i64..40, 0..30)] held: BTreeSet<i64>,
    #[strategy = 0_i64..20] pruned: i64,
) {
    let spans = |positions: &BTreeSet<i64>| positions.iter().map(|&position| [position, position]).collect::<Vec<_>>();
    let (receiver, archive) = (receiving(received(1, &spans(&accepted))), sending(POST, sent(pruned, &spans(&held.iter().copied().filter(|&position| position > pruned).collect()))));
    let (replaced, serving) = (BTreeMap::from([("shop", lost_with_archive(archive))]), BTreeMap::from([("post", receiver)]));
    let homes = BTreeMap::from([(MAIL, "post")]);
    let unsent = conflicts(&replaced, &serving, &homes)
        .into_iter()
        .flat_map(|(_, conflict)| if let Conflict::Unsent { positions, .. } = conflict { positions.into_iter().flatten().collect() } else { Vec::new() });
    let expected = accepted.iter().copied().filter(|position| *position > pruned && !held.contains(position));
    prop_assert_eq!(unsent.collect::<Vec<_>>(), expected.collect::<Vec<_>>(), "accepted {:?}, held {:?} beyond {}", &accepted, &held, pruned);
}
