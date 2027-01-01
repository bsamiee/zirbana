use core::num::NonZero;
use core::time::Duration;
use std::collections::BTreeMap;

use rstest::rstest;
use uuid::Uuid;
use zirbana_monitoring::contact::{Attempt, Contact, Doubt, Locations, Observations, Silence, StoreTime, Unobserved, losses};

use crate::at;

// --- [VALUES] --------------------------------------------------------------------------

const NOW: i64 = 1_000;
const BOOT: Uuid = Uuid::from_u128(7);

// --- [TYPES] ---------------------------------------------------------------------------

#[derive(Clone, Copy)]
struct Message(&'static str, i64, &'static [(&'static str, bool)]);

// --- [OPERATIONS] ----------------------------------------------------------------------

fn judged(subject: &'static str, messages: &[Message]) -> Contact<&'static str, &'static str> {
    let locations = Locations {
        enrolled: BTreeMap::from([("web", Some("web")), ("db", Some("db")), ("mail", Some("mail"))]),
        gateways: BTreeMap::from([("vault", "gate"), ("gate", "edge")]),
        fresh_for: Duration::from_secs(60),
    };
    let records = messages.iter().fold(BTreeMap::new(), |mut records, Message(location, second, answers)| {
        let has_looked = !answers.is_empty();
        let observations = Observations::following(records.remove(location), has_looked.then(|| round(answers.iter().copied())));
        records.insert(*location, (StoreTime(at(*second)), observations));
        records
    });
    locations.contacts(&records, StoreTime(at(NOW))).remove(subject).unwrap_or(Contact::Unknown { reason: Unobserved::Unwatched })
}

// --- [FIXTURES] ------------------------------------------------------------------------

fn round(answers: impl IntoIterator<Item = (&'static str, bool)>) -> BTreeMap<&'static str, Option<Attempt>> {
    let attempt = |answers: bool| if answers { Attempt::Answered { boot: Some(BOOT) } } else { Attempt::Failed };
    let subjects = ["db", "edge", "gate", "mail", "shop", "vault", "web"].map(|subject| (subject, None));
    subjects.into_iter().chain(answers.into_iter().map(|(subject, answers)| (subject, Some(attempt(answers))))).collect()
}

fn silence(since: i64, counts: [usize; 2]) -> Silence {
    let [observers, of] = counts.map(|count| NonZero::new(count).unwrap_or(NonZero::<usize>::MIN));
    Silence { since: StoreTime(at(since)), observers, of }
}

fn silent(since: i64, counts: [usize; 2]) -> Contact<&'static str, &'static str> { Contact::Silent(silence(since, counts)) }

fn reachable(second: i64, missed_by: &[&'static str], boot: Option<Uuid>) -> Contact<&'static str, &'static str> {
    Contact::Reachable { boot, at: StoreTime(at(second)), missed_by: missed_by.iter().copied().collect() }
}

fn outvoted(counts: [usize; 2]) -> Doubt<&'static str> {
    let Silence { observers, of, .. } = silence(0, counts);
    Doubt::Outvoted { observers, of }
}

// --- [TESTS] ---------------------------------------------------------------------------

#[rstest]
#[case::missed_since_the_last_answer("db", &[Message("web", 700, &[("db", true)]), Message("web", 990, &[("db", false), ("mail", true)])], silent(700, [1, 3]))]
#[case::missed_since_anybody_looked("db", &[Message("web", 800, &[("db", false), ("mail", true)]), Message("web", 990, &[("db", false), ("mail", true)])], silent(800, [1, 3]))]
#[case::missed_over_a_restart("db", &[Message("web", 880, &[("db", true)]), Message("web", 900, &[]), Message("web", 990, &[("db", false), ("mail", true)])], silent(880, [1, 3]))]
#[case::missed_over_an_unfinished_look(
    "db",
    &[Message("web", 880, &[("db", true)]), Message("web", 900, &[("mail", true)]), Message("web", 990, &[("db", false), ("mail", true)])],
    silent(880, [1, 3])
)]
#[case::missed_by_all_who_are_heard("db", &[Message("web", 990, &[("db", false), ("mail", true)]), Message("mail", 980, &[("db", false), ("web", true)])], silent(980, [2, 3]))]
#[case::nobody_hears_the_location("db", &[Message("web", 900, &[("db", false), ("mail", true)])], Contact::Unknown { reason: Unobserved::Unwatched })]
#[case::the_location_reaches_nothing("db", &[Message("web", 990, &[("db", false), ("mail", false)])], Contact::Unknown { reason: Unobserved::Isolated })]
#[case::the_location_reaches_itself_alone("db", &[Message("web", 990, &[("db", false), ("web", true)])], Contact::Unknown { reason: Unobserved::Isolated })]
#[case::a_location_that_left("db", &[Message("old", 990, &[("db", false), ("mail", true)])], Contact::Unknown { reason: Unobserved::Unwatched })]
#[case::behind_a_silent_gateway("vault", &[Message("web", 990, &[("vault", false), ("gate", false), ("edge", true), ("mail", true)])], Contact::Unknown { reason: Unobserved::Behind("gate") })]
#[case::behind_a_way_nobody_looked_at("gate", &[Message("web", 990, &[("gate", false), ("mail", true)])], Contact::Unknown { reason: Unobserved::Behind("edge") })]
#[case::it_answers_after_a_silence("db", &[Message("web", 900, &[("db", false), ("mail", true)]), Message("web", 990, &[("db", true)])], reachable(990, &[], Some(BOOT)))]
#[case::half_of_the_locations_miss_it("shop", &[Message("web", 990, &[("shop", false), ("db", true)]), Message("db", 985, &[("shop", true)])], reachable(985, &["web"], Some(BOOT)))]
#[case::the_location_that_reached_it_fell_silent_since("shop", &[Message("db", 950, &[("shop", true)]), Message("web", 990, &[("mail", true)])], reachable(950, &[], Some(BOOT)))]
#[case::its_own_report_arrives("web", &[Message("db", 990, &[("web", false), ("mail", true)]), Message("web", 960, &[("mail", true)])], reachable(960, &["db"], None))]
fn one_answer_is_enough_and_silence_counts_only_from_locations_with_contact(#[case] subject: &'static str, #[case] messages: &[Message], #[case] contact: Contact<&'static str, &'static str>) {
    assert_eq!(judged(subject, messages), contact);
}

#[rstest]
#[case::two_of_three_locations(vec![("web", silent(880, [2, 3]))], vec![("web", Ok(silence(880, [2, 3])))])]
#[case::a_shorter_silence(vec![("web", silent(881, [3, 3]))], vec![("web", Err(Doubt::Recent(StoreTime(at(881)))))])]
#[case::half_of_the_locations(vec![("web", silent(400, [2, 4]))], vec![("web", Err(outvoted([2, 4])))])]
#[case::the_only_location(vec![("web", silent(400, [1, 1]))], vec![("web", Err(outvoted([1, 1])))])]
#[case::a_silent_way_to_it(vec![("web", Contact::Unknown { reason: Unobserved::Behind("gateway") })], vec![("web", Err(Doubt::Unobserved(Unobserved::Behind("gateway"))))])]
#[case::beside_a_machine_that_answers(vec![("db", reachable(NOW, &[], None)), ("web", silent(700, [2, 3]))], vec![("web", Ok(silence(700, [2, 3])))])]
#[case::beside_one_that_a_single_location_misses(
    vec![("db", silent(995, [1, 3])), ("web", silent(700, [2, 3]))],
    vec![("db", Err(outvoted([1, 3]))), ("web", Ok(silence(700, [2, 3])))]
)]
#[case::two_silent_at_once(vec![("db", silent(760, [2, 3])), ("web", silent(700, [2, 3]))], vec![("db", Err(Doubt::Joint(2))), ("web", Err(Doubt::Joint(2)))])]
#[case::beside_one_that_still_serves(vec![("edge", silent(700, [2, 3])), ("web", silent(700, [2, 3]))], vec![("edge", Err(Doubt::Serving)), ("web", Ok(silence(700, [2, 3])))])]
fn a_machine_is_lost_when_most_locations_miss_it_alone_for_long_enough(
    #[case] contacts: Vec<(&'static str, Contact<&'static str, &'static str>)>,
    #[case] verdicts: Vec<(&'static str, Result<Silence, Doubt<&'static str>>)>,
) {
    let judged = losses(contacts.iter().map(|(subject, contact)| (subject, contact)), |subject| *subject == "edge", Duration::from_mins(2), StoreTime(at(NOW)));
    assert_eq!(judged.map(|(subject, verdict)| (*subject, verdict)).collect::<Vec<_>>(), verdicts);
}
