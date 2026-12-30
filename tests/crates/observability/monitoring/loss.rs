use core::num::NonZero;
use core::time::Duration;
use std::collections::{BTreeMap, BTreeSet};

use jiff::Timestamp;
use rstest::rstest;
use zirbana_monitoring::contact::{Contact, StoreTime, Unobserved};
use zirbana_monitoring::loss::{Doubt, Loss, judge};

// --- [FIXTURES] ------------------------------------------------------------------------

const NOW: StoreTime = StoreTime(Timestamp::constant(1_798_600_000, 0));

const TWO: NonZero<usize> = NonZero::new(2).unwrap();

const THREE: NonZero<usize> = NonZero::new(3).unwrap();

const FOUR: NonZero<usize> = NonZero::new(4).unwrap();

const fn silent(seconds: i64, observers: NonZero<usize>, of: NonZero<usize>) -> Contact<&'static str, &'static str> {
    Contact::Silent { since: StoreTime(Timestamp::constant(1_798_600_000 - seconds, 0)), observers, of }
}

// --- [TESTS] ---------------------------------------------------------------------------

#[rstest]
#[case::two_of_three_locations(silent(120, TWO, THREE), true)]
#[case::a_shorter_silence(silent(119, THREE, THREE), false)]
#[case::half_of_the_locations(silent(600, TWO, FOUR), false)]
#[case::the_only_location(silent(600, NonZero::<usize>::MIN, NonZero::<usize>::MIN), false)]
#[case::a_silent_way_to_it(Contact::Unknown { reason: Unobserved::Behind("gateway") }, false)]
fn a_machine_is_lost_when_most_locations_miss_it_for_long_enough(#[case] contact: Contact<&'static str, &'static str>, #[case] is_lost: bool) {
    let verdicts = judge(|_| false, Duration::from_mins(2), &BTreeMap::from([("web", contact)]), NOW);
    assert_eq!(verdicts.get("web").map(Result::is_ok), Some(is_lost), "{verdicts:?}");
}

#[test]
fn machines_silent_at_once_are_no_loss_and_one_among_answering_ones_is() {
    let reachable = Contact::Reachable { boot: None, at: NOW, missed_by: BTreeSet::new() };
    let judged = |db: Contact<&'static str, &'static str>| judge(|_| false, Duration::from_mins(2), &BTreeMap::from([("db", db), ("edge", reachable.clone()), ("web", silent(300, TWO, THREE))]), NOW);
    let since = Timestamp::constant(1_798_599_700, 0);
    assert_eq!(judged(silent(240, TWO, THREE)), BTreeMap::from([("db", Err(Doubt::Joint(2))), ("web", Err(Doubt::Joint(2)))]));
    let lost = Loss { since, observers: TWO, of: THREE };
    assert_eq!(judged(reachable.clone()), BTreeMap::from([("web", Ok(lost))]));
    assert_eq!(judged(silent(5, NonZero::<usize>::MIN, THREE)).get("web"), Some(&Ok(lost)), "one location alone misses the other machine");
}

#[test]
fn a_machine_that_still_serves_is_no_loss_and_hides_none() {
    let contacts = BTreeMap::from([("db", silent(300, TWO, THREE)), ("edge", silent(300, TWO, THREE))]);
    let verdicts = judge(|machine| *machine == "edge", Duration::from_mins(2), &contacts, NOW);
    assert_eq!(verdicts.get("edge"), Some(&Err(Doubt::Serving)));
    assert_eq!(verdicts.get("db").map(Result::is_ok), Some(true), "{verdicts:?}");
}
