use core::num::NonZero;
use core::time::Duration;
use std::collections::{BTreeMap, BTreeSet};

use rstest::rstest;
use uuid::Uuid;
use zirbana_monitoring::contact::{Attempt, Contact, Locations, Observations, Round, StoreTime, Unobserved};

use crate::at;

// --- [FIXTURES] ------------------------------------------------------------------------

const NOW: i64 = 1_000;
const BOOT: Uuid = Uuid::from_u128(7);

#[derive(Clone, Copy)]
struct Message(&'static str, i64, &'static [(&'static str, bool)]);

#[derive(Clone, Copy)]
enum Probe {
    Planned,
    Underway,
    Answered,
    Failed,
}

type Record = (StoreTime, Observations<&'static str>);

fn round(answers: impl IntoIterator<Item = (&'static str, bool)>) -> Round<&'static str> {
    let attempt = |answers: bool| if answers { Attempt::Answered { boot: Some(BOOT) } } else { Attempt::Failed };
    Round { subjects: ["db", "edge", "gate", "mail", "shop", "vault", "web"].into(), attempts: answers.into_iter().map(|(subject, answers)| (subject, attempt(answers))).collect() }
}

fn contact(subject: &'static str, records: &BTreeMap<&'static str, Record>) -> Contact<&'static str, &'static str> {
    let locations = Locations {
        enrolled: BTreeMap::from([("web", Some("web")), ("db", Some("db")), ("mail", Some("mail"))]),
        gateways: BTreeMap::from([("vault", "gate"), ("gate", "edge")]),
        fresh_for: Duration::from_secs(60),
    };
    locations.contacts(records, StoreTime(at(NOW))).remove(subject).unwrap_or(Contact::Unknown { reason: Unobserved::Unwatched })
}

fn judged(subject: &'static str, messages: &[Message]) -> Contact<&'static str, &'static str> {
    let records = messages.iter().fold(BTreeMap::new(), |mut records, Message(location, second, answers)| {
        let observations = Observations::following(records.remove(location), Some(round(answers.iter().copied())));
        records.insert(*location, (StoreTime(at(*second)), observations));
        records
    });
    contact(subject, &records)
}

fn silent(since: i64, observers: usize) -> Contact<&'static str, &'static str> {
    let [observers, of] = [observers, 3].map(|count| NonZero::new(count).unwrap_or(NonZero::<usize>::MIN));
    Contact::Silent { since: StoreTime(at(since)), observers, of }
}

// --- [TESTS] ---------------------------------------------------------------------------

#[rstest]
#[case::missed_since_the_last_answer("db", &[Message("web", 700, &[("db", true)]), Message("web", 990, &[("db", false), ("mail", true)])], silent(700, 1))]
#[case::missed_since_anybody_looked("db", &[Message("web", 800, &[("db", false), ("mail", true)]), Message("web", 990, &[("db", false), ("mail", true)])], silent(800, 1))]
#[case::missed_by_all_who_are_heard("db", &[Message("web", 990, &[("db", false), ("mail", true)]), Message("mail", 980, &[("db", false), ("web", true)])], silent(980, 2))]
#[case::nobody_hears_the_location("db", &[Message("web", 900, &[("db", false), ("mail", true)])], Contact::Unknown { reason: Unobserved::Unwatched })]
#[case::the_location_reaches_nothing("db", &[Message("web", 990, &[("db", false), ("mail", false)])], Contact::Unknown { reason: Unobserved::Isolated })]
#[case::the_location_reaches_itself_alone("db", &[Message("web", 990, &[("db", false), ("web", true)])], Contact::Unknown { reason: Unobserved::Isolated })]
#[case::a_location_that_left("db", &[Message("old", 990, &[("db", false), ("mail", true)])], Contact::Unknown { reason: Unobserved::Unwatched })]
#[case::behind_a_silent_gateway("vault", &[Message("web", 990, &[("vault", false), ("gate", false), ("edge", true), ("mail", true)])], Contact::Unknown { reason: Unobserved::Behind("gate") })]
#[case::behind_a_way_nobody_looked_at("gate", &[Message("web", 990, &[("gate", false), ("mail", true)])], Contact::Unknown { reason: Unobserved::Behind("edge") })]
fn silence_counts_only_from_locations_with_contact(#[case] subject: &'static str, #[case] messages: &'static [Message], #[case] contact: Contact<&'static str, &'static str>) {
    assert_eq!(judged(subject, messages), contact);
}

#[rstest]
#[case::half_of_the_locations_miss_it("shop", &[Message("web", 990, &[("shop", false), ("db", true)]), Message("db", 985, &[("shop", true)])], 985, &["web"], Some(BOOT))]
#[case::the_location_that_reached_it_fell_silent_since("shop", &[Message("db", 950, &[("shop", true)]), Message("web", 990, &[("mail", true)])], 950, &[], Some(BOOT))]
#[case::its_own_report_arrives("web", &[Message("db", 990, &[("web", false), ("mail", true)]), Message("web", 960, &[("mail", true)])], 960, &["db"], None)]
fn one_answer_is_enough_to_be_reachable(#[case] subject: &'static str, #[case] messages: &'static [Message], #[case] second: i64, #[case] missed_by: &[&'static str], #[case] boot: Option<Uuid>) {
    assert_eq!(judged(subject, messages), Contact::Reachable { boot, at: StoreTime(at(second)), missed_by: missed_by.iter().copied().collect() });
}

#[rstest]
#[case::silent_since_its_last_answer(&[(900, Probe::Answered), (940, Probe::Failed), (990, Probe::Failed)], silent(900, 1))]
#[case::silent_since_the_first_look(&[(900, Probe::Failed), (990, Probe::Failed)], silent(900, 1))]
#[case::a_location_that_restarts_and_has_not_looked_yet(&[(880, Probe::Answered), (900, Probe::Planned), (990, Probe::Failed)], silent(880, 1))]
#[case::a_probe_that_is_still_under_way(&[(880, Probe::Answered), (900, Probe::Underway), (990, Probe::Failed)], silent(880, 1))]
#[case::an_answer_after_the_silence(&[(900, Probe::Failed), (990, Probe::Answered)], Contact::Reachable { boot: Some(BOOT), at: StoreTime(at(990)), missed_by: BTreeSet::new() })]
fn one_record_per_location_keeps_since_when_a_subject_is_silent(#[case] records: &'static [(i64, Probe)], #[case] expected: Contact<&'static str, &'static str>) {
    let record = records.iter().fold(None, |previous, (second, probe)| {
        let answers = match probe {
            Probe::Planned => None,
            Probe::Underway => Some(None),
            Probe::Answered => Some(Some(("db", true))),
            Probe::Failed => Some(Some(("db", false))),
        };
        Some((StoreTime(at(*second)), Observations::following(previous, answers.map(|answer| round(answer.into_iter().chain([("mail", true)]))))))
    });
    assert_eq!(contact("db", &record.map(|record| ("web", record)).into_iter().collect()), expected);
}
