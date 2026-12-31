use core::assert_matches;
use core::cmp::Ordering;
use core::num::NonZero;

use itertools::Itertools;
use proptest::collection::{btree_map, vec};
use proptest::prelude::{Just, Strategy, TestCaseError, any, prop_assert};
use proptest::{prop_oneof, property_test, sample};
use rstest::rstest;
use zirbana_rollouts::copies::{Action, Member, Members, Place, Split, State, Version, Versions, Weight, WeightError, Workload};

use crate::{Change, both, capacity, changed, each, hosts, members, place, rounds, serving};

// --- [VALUES] --------------------------------------------------------------------------

const BOTH: [Version; 2] = [Version::Candidate, Version::Stable];

const KEYS: [&str; 4] = ["a", "b", "c", "d"];

// --- [FIXTURES] ------------------------------------------------------------------------

fn exclusive(desired: usize, ids: impl IntoIterator<Item = u32>) -> Place<u32> { Place { is_exclusive: true, ..place(desired, Some(0), vec![], serving(ids)) } }

fn counts(rounds: &[Workload<&'static str, u32>]) -> Vec<(usize, usize)> { rounds.iter().map(Workload::serving).map(|Versions { candidate, stable }| (candidate, stable)).dedup().collect() }

fn copies() -> impl Strategy<Value = Vec<(State, bool)>> { vec((prop_oneof![4 => Just(State::Serving), 1 => Just(State::Draining), 1 => Just(State::Stopped)], any::<bool>()), 0..5) }

fn room() -> impl Strategy<Value = (usize, Option<usize>)> { (0..5_usize, prop_oneof![Just(None), Just(Some(0)), (1..5_usize).prop_map(Some)]) }

fn workloads() -> impl Strategy<Value = Workload<&'static str, u32>> {
    let places = btree_map(sample::select(&KEYS), (room(), proptest::bool::weighted(0.25), copies(), copies()), 1..5);
    let only = prop_oneof![4 => Just(None), 1 => Just(Some(Version::Stable))];
    (0..12_usize, 0..10_usize, only, places).prop_map(|(desired, surge, only, places)| {
        let numbered = |first: u32, copies: Vec<(State, bool)>| (first..).zip(copies).map(|(id, (state, is_busy))| Member { id, state, is_busy, is_superseded: false }).collect::<Vec<_>>();
        let places = (0..).step_by(10).zip(places).map(|(first, (key, ((desired, room), is_exclusive, candidate, stable)))| {
            let candidate = candidate.into_iter().filter(|_| !is_exclusive).collect();
            (key, Place { is_exclusive, ..place(desired, room, numbered(first, candidate), numbered(first + 5, stable)) })
        });
        Workload { only, ..hosts(desired, surge, places) }
    })
}

fn splits() -> impl Strategy<Value = Split> {
    prop_oneof![1 => Just(Split::Stable), 1 => Just(Split::Both(Weight::WHOLE)), 4 => (1..=100_u8).prop_filter_map("a weight", |percent| both(percent).ok())]
}

fn changes() -> impl Strategy<Value = Change> {
    let key = || sample::select(&KEYS);
    prop_oneof![
        2 => (0..14_usize).prop_map(Change::Count),
        2 => (key(), room()).prop_map(|(key, (desired, room))| Change::Room(Some(key), desired, room)),
        1 => key().prop_map(|key| Change::Room(Some(key), 0, Some(0))),
        1 => Just(Change::Room(None, 0, Some(0))),
        1 => key().prop_map(Change::Loss),
        2 => Just(Change::NewerRelease),
        1 => Just(Change::Completion),
    ]
}

// --- [TESTS] ---------------------------------------------------------------------------

// --- [COPIES]

#[rstest]
#[case::a_part_beside_former_copies_that_fill_their_place(hosts(20, 20, [("web", place(20, Some(0), vec![], serving(0..20)))]), both(50), (10, 10))]
#[case::a_worker_that_wakes(hosts(4, 4, [("web", place(0, None, vec![], vec![]))]), both(50), (2, 4))]
#[case::a_former_copy_that_was_lost(hosts(2, 2, [("web", place(2, None, serving([1]), serving([2])))]), both(10), (1, 2))]
#[case::one_copy_at_its_only_place(hosts(1, 1, [("web", place(1, Some(0), vec![], serving([1])))]), both(10), (0, 1))]
#[case::half_of_one_exclusive_place(hosts(2, 2, [("a", exclusive(2, [1, 2]))]), both(50), (0, 2))]
#[case::half_of_two_exclusive_places(hosts(4, 2, [("a", exclusive(2, [1, 2])), ("b", exclusive(2, [3, 4]))]), both(50), (2, 2))]
#[case::a_tenth_of_two_exclusive_places(hosts(4, 2, [("a", exclusive(2, [1, 2])), ("b", exclusive(2, [3, 4]))]), both(10), (0, 4))]
#[case::the_whole_of_an_exclusive_place(hosts(2, 2, [("a", exclusive(2, [1, 2]))]), both(100), (2, 0))]
#[case::a_return_where_more_new_copies_run_than_fit(hosts(4, 0, [("web", place(3, Some(0), serving(1..5), vec![]))]), Ok(Split::Stable), (0, 3))]
#[case::a_program_that_the_present_version_lacks(Workload { only: Some(Version::Candidate), ..hosts(4, 4, [("web", place(4, None, serving(1..5), vec![]))]) }, Ok(Split::Stable), (0, 0))]
fn a_split_leads_to_the_copies_a_plan_shows(
    #[case] workload: Workload<&'static str, u32>,
    #[case] split: Result<Split, WeightError>,
    #[case] (candidate, stable): (usize, usize),
) -> Result<(), WeightError> {
    let (split, expected) = (split?, Versions { candidate, stable });
    let planned = workload.outlook(split).0;
    assert_eq!((planned, rounds(workload, split).last().map(Workload::serving)), (expected, Some(expected)));
    Ok(())
}

#[test]
fn a_cluster_is_told_how_many_copies_of_a_version_to_run() -> Result<(), WeightError> {
    let cluster = |desired, room, candidate, stable| Place { members: Versions { candidate: Members::Count(candidate), stable: Members::Count(stable) }, ..place(desired, room, vec![], vec![]) };
    let told = |version, copies| Action::Scale { place: &"cluster", version, copies };
    let shared = |candidate, stable| hosts(10, 2, [("cluster", cluster(10, Some(2), candidate, stable))]);
    assert_eq!(shared(0, 10).actions(both(50)?), [told(Version::Candidate, 2)]);
    assert_eq!(shared(2, 10).actions(both(50)?), [told(Version::Stable, 8)]);

    let alone = |stable| hosts(3, 3, [("cluster", Place { is_exclusive: true, ..cluster(3, Some(0), 0, stable) })]);
    assert_eq!(alone(3).actions(both(100)?), [told(Version::Stable, 0)]);
    assert_eq!(alone(0).actions(both(100)?), [told(Version::Candidate, 3)]);

    let left = |web| Workload { only: Some(Version::Stable), ..hosts(2, 2, [("cluster", cluster(0, Some(0), 0, 2)), ("web", place(2, None, vec![], web))]) };
    assert_eq!(left(vec![]).actions(Split::Stable), [Action::Start { place: &"web", version: Version::Stable }; 2]);
    assert_eq!(left(serving([1, 2])).actions(Split::Stable), [told(Version::Stable, 0)]);
    Ok(())
}

#[test]
fn a_former_copy_elsewhere_serves_until_the_next_version_took_the_place_it_waits_for() -> Result<(), WeightError> {
    let moved = rounds(hosts(1, 1, [("data", exclusive(0, [1])), ("web", exclusive(1, [2]))]), both(100)?);
    assert_eq!(counts(&moved), [(0, 2), (0, 1), (1, 1), (1, 0)]);
    let spread = rounds(hosts(2, 2, [("data", exclusive(0, [1])), ("near", exclusive(1, [2])), ("web", exclusive(1, [3]))]), both(100)?);
    assert_eq!(spread.iter().map(|workload| workload.serving().total()).min(), Some(2), "{spread:?}");
    Ok(())
}

#[rstest]
#[case::beside_it(1, place(2, Some(1), vec![], serving([1, 2])), &[2, 3])]
#[case::without_a_surge(0, place(2, None, vec![], serving([1, 2])), &[1, 2])]
#[case::without_room(2, place(2, Some(0), vec![], serving([1, 2])), &[1, 2])]
#[case::where_copies_exclude_each_other(2, Place { is_exclusive: true, ..place(2, Some(1), vec![], serving([1, 2])) }, &[1, 2])]
fn an_outdated_copy_leaves_only_where_its_successor_fits(#[case] surge: usize, #[case] web: Place<u32>, #[case] expected: &[u32]) {
    let renewed = rounds(hosts(2, surge, [("web", web)]).renewed(|id| *id == 1), Split::Stable);
    let left = renewed.last().into_iter().flat_map(|last| last.places.values()).flat_map(|web| each(&web.members.stable));
    assert_eq!(left.filter(|member| member.state == State::Serving).map(|member| member.id).collect_vec(), expected);
}

#[test]
fn superseded_copies_leave_first_then_those_without_a_place_and_busy_ones_last() {
    let web = serving(2..6).into_iter().map(|member| Member { is_busy: matches!(member.id, 2 | 5), is_superseded: member.id == 5, ..member }).collect();
    let workload = hosts(1, 1, [("cordoned", place(0, Some(0), vec![], serving([1]))), ("web", place(1, Some(3), vec![], web))]);
    assert_eq!(workload.actions(Split::Stable), [&5, &1, &3, &4].map(Action::Drain));
}

// --- [VISITORS]

#[test]
fn copies_leave_as_visitors_reach_the_others_and_a_return_waits_for_none() -> Result<(), WeightError> {
    let beside = |candidate, stable| hosts(2, 0, [("web", place(2, Some(2), candidate, stable))]);
    let unreached = beside(members(State::Ready, [1, 2]), serving([3, 4]));
    assert_eq!((unreached.actions(both(100)?), unreached.weights(both(100)?)), (vec![], Versions { candidate: None, stable: Some(Weight::WHOLE) }));
    let half = beside([serving([1]), members(State::Ready, [2])].concat(), serving([3, 4]));
    assert_eq!(half.actions(both(100)?), [Action::Drain(&3)]);
    let returning = beside(serving([1, 2]), members(State::Ready, [3, 4]));
    assert_eq!(returning.actions(Split::Stable), [&1, &2].map(Action::Drain));
    Ok(())
}

#[rstest]
#[case::the_declared_part_while_both_have_room(10, (1, 10), both(10), (Some(100_000), Some(900_000)))]
#[case::the_part_the_former_copies_cannot_carry(4, (1, 3), both(10), (Some(250_000), Some(750_000)))]
#[case::no_more_than_the_new_copies_carry(10, (2, 8), both(50), (Some(200_000), Some(800_000)))]
#[case::nobody_to_a_version_without_a_copy(1, (0, 1), both(100), (None, Some(1_000_000)))]
#[case::all_back_at_once_where_the_former_copies_stayed(10, (5, 10), Ok(Split::Stable), (None, Some(1_000_000)))]
#[case::back_as_far_as_the_former_copies_carry(10, (5, 7), Ok(Split::Stable), (Some(300_000), Some(700_000)))]
#[case::nobody_while_no_copy_serves(1, (0, 0), both(100), (None, None))]
fn visitors_follow_what_the_serving_copies_carry(
    #[case] desired: usize,
    #[case] (candidate, stable): (u32, u32),
    #[case] split: Result<Split, WeightError>,
    #[case] visitors: (Option<u32>, Option<u32>),
) -> Result<(), WeightError> {
    let weights = hosts(desired, desired, [("web", place(desired, None, serving(0..candidate), serving(100..100 + stable)))]).weights(split?);
    let millionths = |weight: Option<Weight>| weight.map(NonZero::<u32>::from).map(NonZero::get);
    assert_eq!((millionths(weights.candidate), millionths(weights.stable)), visitors);
    Ok(())
}

#[rstest]
fn a_weight_is_a_part_of_the_whole(#[values(0.0, 1.0e-9, 1.1, f64::NAN)] fraction: f64) {
    assert_matches!(Weight::try_from(fraction), Err(_));
}

// --- [LAWS]

fn loses_nothing(round: &Workload<&'static str, u32>, split: Split) -> Result<(), TestCaseError> {
    let (serves, weights, actions) = (round.serving(), round.weights(split), round.actions(split));
    let resumes = |member: &Member<u32>| actions.contains(&Action::Resume(&member.id));
    let drains = |member: &Member<u32>| actions.contains(&Action::Drain(&member.id));
    let stops = |member: &Member<u32>| actions.contains(&Action::Stop(&member.id));
    let mut named = actions.iter().filter_map(|action| match action {
        Action::Resume(id) | Action::Drain(id) | Action::Stop(id) => Some(*id),
        Action::Start { .. } | Action::Scale { .. } => None,
    });
    prop_assert!(named.all_unique(), "a copy gets two actions in {round:?}");
    let counted = |copies: usize| u32::try_from(copies).map_or(f64::INFINITY, f64::from);
    for version in BOTH {
        let carried = weights[version].map_or(0.0, f64::from) * counted(round.desired.min(serves.total()));
        prop_assert!(carried <= counted(serves[version]) + 1.0e-4, "copies of {version:?} carry {carried} in {round:?}");
    }

    for (key, place) in &round.places {
        let all = || place.members.both().into_iter().flat_map(each);
        let running = all().filter(|member| member.state != State::Stopped || resumes(member)).count();
        let started = actions.iter().filter(|action| matches!(action, Action::Start { place: at, .. } if *at == key)).count();
        prop_assert!(capacity(place) > 0 || !all().any(|member| resumes(member) || stops(member)), "a copy at a silent place is not left alone in {round:?}");
        prop_assert!(place.is_exclusive || !all().any(stops) || running + started >= capacity(place), "a copy ends early beside free room in {round:?}");
        let mut versions = place.members.both().into_iter().map(each);
        prop_assert!(!place.is_exclusive || versions.any(|copies| copies.iter().all(|member| member.state == State::Stopped)), "versions that exclude each other share {round:?}");
        for version in BOTH {
            let (copies, starts) = (each(&place.members[version]), actions.contains(&Action::Start { place: key, version }));
            let mut idle = copies.iter().filter(|member| matches!(member.state, State::Draining | State::Stopped));
            prop_assert!(!starts || round.only.is_some() || split.versions().contains(&version), "a copy of a version that leaves starts in {round:?}");
            prop_assert!(!copies.iter().any(|member| member.is_superseded && resumes(member)), "a superseded copy serves again in {round:?}");
            prop_assert!(!starts || idle.all(|member| member.is_superseded || resumes(member) || stops(member)), "a copy starts beside one that could serve again in {round:?}");
            let (left, stayed) = copies.iter().filter(|member| member.state == State::Serving).partition::<Vec<_>, _>(|member| drains(member));
            let turn = |member: &Member<u32>| (!member.is_superseded, member.is_busy);
            prop_assert!(left.iter().cartesian_product(&stayed).all(|(left, stayed)| turn(left) <= turn(stayed)), "a copy leaves before its turn in {round:?}");
        }
    }

    let leaving = round.places.values().map(|place| (place, place.members.both().into_iter().flat_map(each).filter(|member| drains(member)).count())).filter(|(_, copies)| *copies > 0).collect_vec();
    let arriving = actions.iter().filter(|action| matches!(action, Action::Start { .. } | Action::Resume(_))).count();
    let (earlier, room) = (serves.total(), round.places.values().map(capacity).sum::<usize>());
    let left = earlier - leaving.iter().map(|(_, copies)| copies).sum::<usize>();
    let is_whole = earlier >= round.desired.min(room) || round.places.values().any(|place| place.is_exclusive);
    let makes_way = room > 0 && arriving == 0 && is_whole && matches!(leaving[..], [(place, copies)] if place.is_exclusive || copies == 1);
    prop_assert!(leaving.is_empty() || left >= round.desired || makes_way, "{left} of {earlier} copies stay in {round:?}");
    prop_assert!(leaving.is_empty() || split == Split::Stable || earlier.max(room) >= round.desired, "a step takes a copy while places are missing in {round:?}");
    prop_assert!(left + arriving <= earlier.max(round.desired + round.surge), "too many copies after {round:?}");
    Ok(())
}

fn reaches(split: Split, followed: &[Workload<&'static str, u32>]) -> Result<(), TestCaseError> {
    let Some(last) = followed.last() else { return Ok(()) };
    let serves = |members: &Members<u32>| each(members).iter().filter(|member| member.state == State::Serving).count();
    let fill = |place: &Place<u32>| place.members.both().into_iter().map(serves).sum::<usize>().cmp(&capacity(place));
    let places = || last.places.values();
    prop_assert!(last.actions(split).is_empty(), "{split:?} never ends");
    let is_returned = |place: &Place<u32>| serves(&place.members.candidate) == 0 || fill(place).is_gt() && (place.is_exclusive || serves(&place.members.stable) >= capacity(place));
    prop_assert!(split != Split::Stable || places().all(is_returned), "the new version serves on in {last:?}");
    let (is_shared, has_room) = (places().all(|place| !place.is_exclusive), places().map(capacity).sum::<usize>() >= last.desired);
    let [is_over, is_under] = [Ordering::Greater, Ordering::Less].map(|filled| places().any(|place| fill(place) == filled));
    prop_assert!(!(is_shared && is_over && is_under), "a copy without a place stays beside free room in {last:?}");
    if is_shared && has_room {
        let (end, desired) = (last.serving(), last.desired);
        prop_assert!(followed.iter().all(|round| round.outlook(split).0 == end), "a plan shows other copies than those of {last:?}");
        prop_assert!(places().flat_map(|place| each(&place.members.stable)).all(|member| !member.is_superseded || member.state != State::Serving), "a superseded copy stays in {last:?}");
        prop_assert!((split != Split::Stable && last.only.is_none()) || end == Versions { candidate: 0, stable: desired }, "{last:?}");
        prop_assert!(split != Split::Both(Weight::WHOLE) || last.only.is_some() || end.candidate == desired, "{last:?}");
    }
    Ok(())
}

#[property_test]
fn no_change_loses_copies_or_visitors_and_every_split_is_reached(
    #[strategy = workloads()] workload: Workload<&'static str, u32>,
    #[strategy = vec((splits(), changes(), 0..6_usize), 1..6)] played: Vec<(Split, Change, usize)>,
) {
    let mut workload = workload;
    for (split, change, interrupted) in played {
        let followed = rounds(changed(&workload, &change), split);
        followed.iter().try_for_each(|round| loses_nothing(round, split))?;
        reaches(split, &followed)?;
        let Some(reached) = followed.into_iter().take(interrupted + 1).next_back() else { break };
        workload = reached;
    }
}
