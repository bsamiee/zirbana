use core::iter;
use core::num::NonZero;
use std::collections::BTreeMap;

use itertools::Itertools;
use proptest::collection::{btree_map, vec};
use proptest::prelude::{Just, Strategy, any, prop_assert};
use proptest::{prop_oneof, property_test, sample};
use rstest::rstest;
use zirbana_rollouts::copies::{Action, Member, Members, Place, Split, State, Version, Versions, Weight, WeightError, Workload};

use crate::{both, completed, hosts, is_unshared, members, rounds, stable, superseded};

// --- [FIXTURES] ------------------------------------------------------------------------

fn counts(rounds: &[Workload<&'static str, u32>]) -> Vec<(usize, usize)> { rounds.iter().map(Workload::serving).map(|Versions { candidate, stable }| (candidate, stable)).dedup().collect() }

fn states() -> impl Strategy<Value = State> { prop_oneof![4 => Just(State::Serving), 1 => Just(State::Draining), 1 => Just(State::Stopped)] }

fn group() -> impl Strategy<Value = Members<u32>> {
    let each = vec((states(), any::<bool>()), 0..5).prop_map(|members| Members::Each(members.into_iter().map(|(state, is_busy)| Member { id: 0, state, is_busy, is_superseded: false }).collect()));
    prop_oneof![1 => (0..4_usize).prop_map(Members::Count), 4 => each]
}

fn room() -> impl Strategy<Value = (usize, Option<usize>)> { (0..5_usize, prop_oneof![Just(None), Just(Some(0)), (1..5_usize).prop_map(Some)]) }

fn workloads() -> impl Strategy<Value = Workload<&'static str, u32>> {
    let places = btree_map(sample::select(vec!["a", "b", "c", "d"]), (room(), sample::select(vec![false, false, false, true]), group(), group()), 1..5);
    (0..12_usize, 0..10_usize, places).prop_map(|(desired, surge, places)| {
        let numbered = |offset: u32, members: Members<u32>| match members {
            Members::Count(serving) => Members::Count(serving),
            Members::Each(members) => Members::Each((offset..).zip(members).map(|(id, member)| Member { id, ..member }).collect()),
        };
        let places = (0..).step_by(10).zip(places).map(|(first, (key, ((desired, room), is_exclusive, candidate, stable)))| {
            let candidate = if is_exclusive { Members::Each(Vec::new()) } else { numbered(first, candidate) };
            (key, Place { desired, room, is_exclusive, members: Versions { candidate, stable: numbered(first + 5, stable) } })
        });
        hosts(desired, surge, places)
    })
}

fn splits() -> impl Strategy<Value = Split> {
    prop_oneof![1 => Just(Split::Stable), 1 => Just(Split::Both(Weight::WHOLE)), 4 => (1..=100_u8).prop_filter_map("a weight", |percent| both(percent).ok())]
}

#[derive(Debug, Clone)]
enum Change {
    Count(usize),
    Room(&'static str, usize, Option<usize>),
    Cordon,
    Loss(&'static str),
    NewerRelease,
    Completion,
}

fn changes() -> impl Strategy<Value = Change> {
    let key = || sample::select(vec!["a", "b", "c", "d"]);
    prop_oneof![
        2 => (0..14_usize).prop_map(Change::Count),
        2 => (key(), room()).prop_map(|(key, (desired, room))| Change::Room(key, desired, room)),
        1 => key().prop_map(|key| Change::Room(key, 0, Some(0))),
        1 => Just(Change::Cordon),
        1 => key().prop_map(Change::Loss),
        2 => Just(Change::NewerRelease),
        1 => Just(Change::Completion),
    ]
}

fn changed(workload: Workload<&'static str, u32>, change: &Change) -> Workload<&'static str, u32> {
    let each = |edit: &dyn Fn(&'static str, &Place<u32>) -> Option<Place<u32>>| workload.places.iter().filter_map(|(&key, place)| Some((key, edit(key, place)?))).collect::<BTreeMap<_, _>>();
    match *change {
        Change::Count(desired) => Workload { desired, ..workload },
        Change::Room(changed, desired, room) => Workload {
            places: each(&|key, place| Some(if key == changed { Place { desired, room, is_exclusive: place.is_exclusive, members: place.members.clone() } } else { place.clone() })),
            ..workload
        },
        Change::Cordon => Workload { places: each(&|_, place| Some(Place { desired: 0, room: Some(0), is_exclusive: place.is_exclusive, members: place.members.clone() })), ..workload },
        Change::Loss(lost) => Workload { places: each(&|key, place| (key != lost).then(|| place.clone())), ..workload },
        Change::NewerRelease => Workload { places: each(&|_, place| Some(superseded(place))), ..workload },
        Change::Completion => Workload { places: each(&|_, place| Some(completed(place))), ..workload },
    }
}

fn is_superseded(members: &Members<u32>) -> bool {
    match members {
        Members::Count(_) => false,
        Members::Each(members) => members.iter().any(|member| member.is_superseded && member.state == State::Serving),
    }
}

fn stayed(before: &Workload<&'static str, u32>, after: &Workload<&'static str, u32>) -> Vec<(usize, usize)> {
    let place = |(key, earlier): (&&'static str, &Place<u32>)| {
        let groups = [(&earlier.members.candidate, Version::Candidate), (&earlier.members.stable, Version::Stable)].map(|(members, version)| {
            let later = after.places.get(key).map(|place| &place.members[version]);
            match (members, later) {
                (Members::Count(serving), Some(Members::Count(left))) => (*serving, *serving.min(left)),
                (Members::Each(members), Some(Members::Each(left))) => {
                    let serving = members.iter().filter(|member| member.state == State::Serving);
                    let staying = serving.clone().filter(|member| left.iter().any(|later| later.id == member.id && later.state == State::Serving));
                    (serving.count(), staying.count())
                }
                (Members::Count(_) | Members::Each(_), _) => (0, 0),
            }
        });
        groups.into_iter().fold((0, 0), |(serving, staying), (more, left)| (serving + more, staying + left))
    };
    before.places.iter().map(place).collect()
}

// --- [TESTS] ---------------------------------------------------------------------------

// --- [ROOM]

#[rstest]
#[case::between_releases(0, 2, Split::Stable)]
#[case::in_the_middle_of_one(1, 1, Split::Both(Weight::WHOLE))]
#[case::while_the_new_version_returns(1, 1, Split::Stable)]
fn copies_that_have_no_other_place_stay_and_serve(#[case] candidate: u32, #[case] former: u32, #[case] split: Split) {
    let cordoned =
        Place { members: Versions { candidate: Members::Each(members(State::Serving, 0..candidate)), stable: Members::Each(members(State::Serving, 10..10 + former)) }, ..stable(0, Some(0), []) };
    assert_eq!(hosts(2, 2, [("web", cordoned)]).actions(split), []);
}

#[test]
fn a_step_takes_no_copy_while_a_lost_machine_leaves_too_few_and_a_return_does() -> Result<(), WeightError> {
    let left = hosts(2, 2, [("web", stable(1, Some(0), [1]))]);
    assert_eq!(left.actions(both(100)?), []);
    let returning = Place { members: Versions { candidate: Members::Each(members(State::Serving, [1])), stable: Members::Each(Vec::new()) }, ..stable(1, Some(0), []) };
    assert_eq!(hosts(2, 2, [("web", returning)]).actions(Split::Stable), [Action::Drain(&1)]);
    Ok(())
}

#[test]
fn copies_at_a_place_that_does_not_answer_count_as_none_and_are_left_alone() {
    let silent = Place { members: Versions { candidate: Members::Each(Vec::new()), stable: Members::Each(members(State::Draining, [1, 2])) }, ..stable(0, Some(0), []) };
    let answering = Place { members: Versions { candidate: Members::Each(members(State::Serving, [3, 4])), stable: Members::Each(Vec::new()) }, ..stable(2, Some(0), []) };
    let returning = hosts(2, 2, [("answering", answering), ("silent", silent)]);
    assert_eq!(returning.weights(Split::Stable), Versions { candidate: Some(Weight::WHOLE), stable: None });
    assert_eq!(returning.actions(Split::Stable), [Action::Drain(&3)]);
}

#[test]
fn a_cordoned_machine_is_emptied_as_far_as_the_others_have_room() {
    let workload = hosts(4, 4, [("cordoned", stable(0, Some(0), [1, 2])), ("web", stable(3, Some(0), [3, 4]))]);
    let emptied = rounds(workload, Split::Stable);
    assert_eq!(counts(&emptied), [(0, 4), (0, 5), (0, 4)]);
    assert_eq!(emptied.last().map(|last| stayed(last, last)), Some(vec![(1, 1), (3, 3)]));
}

// --- [EXCLUSIVE_PLACES]

#[rstest]
#[case::the_whole(both(100), &["a"], &[(0, 2), (0, 0), (2, 0)])]
#[case::half_of_one_place(both(50), &["a"], &[(0, 2)])]
#[case::half_of_two_places(both(50), &["a", "b"], &[(0, 4), (0, 2), (2, 2)])]
#[case::a_tenth_of_two_places(both(10), &["a", "b"], &[(0, 4)])]
fn versions_that_exclude_each_other_never_share_a_place(#[case] split: Result<Split, WeightError>, #[case] keys: &[&'static str], #[case] expected: &[(usize, usize)]) -> Result<(), WeightError> {
    let places = (0..).step_by(2).zip(keys).map(|(first, &key)| (key, Place { is_exclusive: true, ..stable(2, Some(0), first..first + 2) }));
    let changed = rounds(hosts(2 * keys.len(), 2, places), split?);
    assert_eq!(counts(&changed), expected);
    assert!(changed.iter().flat_map(|workload| workload.places.values()).all(is_unshared), "{changed:?}");
    Ok(())
}

#[test]
fn an_exclusive_place_of_a_cluster_is_empty_before_the_next_version() -> Result<(), WeightError> {
    let cluster = |candidate, stable| {
        let members = Versions { candidate: Members::Count(candidate), stable: Members::Count(stable) };
        hosts(3, 3, [("cluster", Place { desired: 3, room: Some(0), is_exclusive: true, members })])
    };
    assert_eq!(cluster(0, 3).actions(both(100)?), [Action::Scale { place: &"cluster", version: Version::Stable, copies: 0 }]);
    assert_eq!(cluster(0, 0).actions(both(100)?), [Action::Scale { place: &"cluster", version: Version::Candidate, copies: 3 }]);
    Ok(())
}

#[test]
fn a_copy_that_excludes_the_next_one_ends_first_and_comes_back_on_a_return() -> Result<(), WeightError> {
    let alone = hosts(1, 1, [("web", stable(1, Some(0), [1]))]);
    let advanced = rounds(alone, both(100)?);
    assert_eq!(counts(&advanced), [(0, 1), (0, 0), (1, 0)]);
    let returned = advanced.last().map_or_else(Vec::new, |last| rounds(last.clone(), Split::Stable));
    assert_eq!(counts(&returned), [(1, 0), (0, 0), (0, 1)]);
    assert_eq!(returned.last().and_then(|last| last.places.get("web")).map(|web| web.members.stable.clone()), Some(Members::Each(members(State::Serving, [1]))), "the former copy itself serves again");
    Ok(())
}

#[test]
fn an_unchanged_version_serves_at_its_new_place_before_it_leaves_the_former_one() {
    let moving = Workload { only: Some(Version::Stable), ..hosts(2, 2, [("web", stable(0, Some(0), [1, 2])), ("cluster", stable(2, None, []))]) };
    let moved = rounds(moving, Split::Stable);
    assert_eq!(counts(&moved), [(0, 2), (0, 4), (0, 2)]);
    let left = moved.last().and_then(|workload| workload.places.get("web")).map(|place| &place.members.stable);
    assert_eq!(left, Some(&Members::Each(members(State::Draining, [1, 2]))));
}

#[test]
fn a_former_copy_elsewhere_serves_until_the_next_version_took_the_place_it_waits_for() -> Result<(), WeightError> {
    let exclusive = |desired, id| Place { is_exclusive: true, ..stable(desired, Some(0), [id]) };
    let moved = rounds(hosts(1, 1, [("data", exclusive(0, 1)), ("web", exclusive(1, 2))]), both(100)?);
    assert_eq!(counts(&moved), [(0, 2), (0, 1), (1, 1), (1, 0)]);
    let spread = rounds(hosts(2, 2, [("data", exclusive(0, 1)), ("near", exclusive(1, 2)), ("web", exclusive(1, 3))]), both(100)?);
    assert_eq!(spread.iter().map(|workload| workload.serving().total()).min(), Some(2), "{spread:?}");
    Ok(())
}

#[test]
fn a_step_leaves_the_only_place_to_the_former_version() -> Result<(), WeightError> {
    let alone = hosts(1, 1, [("web", stable(1, Some(0), [1]))]);
    assert_eq!(alone.actions(both(10)?), []);
    assert_eq!(alone.weights(both(10)?), Versions { candidate: None, stable: Some(Weight::WHOLE) });
    Ok(())
}

#[test]
fn copies_without_surge_change_one_by_one() -> Result<(), WeightError> {
    let changed = rounds(hosts(3, 0, [("web", stable(3, None, [1, 2, 3]))]), both(100)?);
    assert_eq!(counts(&changed), [(0, 3), (0, 2), (1, 2), (1, 1), (2, 1), (2, 0), (3, 0)]);
    Ok(())
}

// --- [CHANGED_COUNTS]

#[test]
fn a_peak_in_the_middle_of_a_step_ends_no_copy_the_visitors_need() -> Result<(), WeightError> {
    let place = Place { members: Versions { candidate: Members::Each(members(State::Serving, [1])), stable: Members::Each(members(State::Serving, 2..20)) }, ..stable(20, Some(0), []) };
    let grown = rounds(hosts(20, 20, [("web", place)]), both(50)?);
    let least = grown.iter().map(|workload| workload.serving().total()).min();
    assert_eq!((least, counts(&grown).last()), (Some(19), Some(&(10, 10))));
    Ok(())
}

#[test]
fn a_worker_that_wakes_during_a_step_gets_both_versions() -> Result<(), WeightError> {
    let asleep = hosts(0, 0, [("web", stable(0, None, []))]);
    assert_eq!(asleep.actions(both(50)?), []);
    assert_eq!(counts(&rounds(Workload { desired: 4, surge: 4, ..asleep }, both(50)?)), [(0, 0), (2, 4)]);
    Ok(())
}

#[test]
fn a_former_copy_that_is_lost_during_a_step_starts_again() -> Result<(), WeightError> {
    let members = Versions { candidate: Members::Each(members(State::Serving, [1])), stable: Members::Each(members(State::Serving, [2])) };
    let workload = hosts(2, 2, [("web", Place { members, ..stable(2, None, []) })]);
    assert_eq!(workload.actions(both(10)?), [Action::Start { place: &"web", version: Version::Stable }]);
    Ok(())
}

// --- [ORDER]

#[test]
fn a_drain_a_step_and_fewer_copies_together_end_no_more_than_one_of_them() -> Result<(), WeightError> {
    let workload = hosts(4, 4, [("cordoned", stable(0, Some(0), [1, 2])), ("web", stable(4, Some(0), [3, 4, 5]))]);
    assert_eq!(workload.actions(both(50)?), [Action::Start { place: &"web", version: Version::Candidate }, Action::Drain(&1)]);
    Ok(())
}

#[test]
fn copies_leave_a_cordoned_machine_first_and_busy_ones_last() {
    let busy = Members::Each(vec![Member { id: 3, state: State::Serving, is_busy: true, is_superseded: false }, Member { id: 4, state: State::Serving, is_busy: false, is_superseded: false }]);
    let workload = hosts(1, 1, [("cordoned", stable(0, Some(0), [1])), ("web", Place { members: Versions { candidate: Members::Each(Vec::new()), stable: busy }, ..stable(1, Some(1), []) })]);
    assert_eq!(workload.actions(Split::Stable), [Action::Drain(&1), Action::Drain(&4)]);
}

#[test]
fn a_draining_copy_serves_again_before_another_starts() {
    let draining = Members::Each([members(State::Serving, [1]), members(State::Draining, [2])].concat());
    let workload = hosts(3, 3, [("web", Place { members: Versions { candidate: Members::Each(Vec::new()), stable: draining }, ..stable(3, None, []) })]);
    assert_eq!(workload.actions(Split::Stable), [Action::Resume(&2), Action::Start { place: &"web", version: Version::Stable }]);
}

#[test]
fn a_draining_copy_ends_early_only_where_its_place_is_needed() -> Result<(), WeightError> {
    let draining = |room| hosts(1, 1, [("web", Place { members: Versions { candidate: Members::Each(Vec::new()), stable: Members::Each(members(State::Draining, [1])) }, ..stable(1, room, []) })]);
    assert_eq!(draining(Some(0)).actions(both(100)?), [Action::Stop(&1)]);
    assert_eq!(draining(Some(1)).actions(both(100)?), [Action::Start { place: &"web", version: Version::Candidate }]);
    Ok(())
}

#[test]
fn versions_that_divide_a_place_of_draining_copies_ask_each_copy_for_one_thing() -> Result<(), WeightError> {
    let draining = Versions { candidate: Members::Each(Vec::new()), stable: Members::Each(members(State::Draining, 1..5)) };
    let workload = hosts(4, 4, [("web", Place { members: draining, ..stable(4, Some(0), []) })]);
    assert_eq!(workload.actions(both(50)?), [Action::Stop(&1), Action::Stop(&2), Action::Resume(&3), Action::Resume(&4)]);
    Ok(())
}

#[test]
fn a_cluster_gets_one_number_for_each_version() -> Result<(), WeightError> {
    let cluster = |candidate, stable| {
        hosts(10, 2, [("cluster", Place { desired: 10, room: Some(2), is_exclusive: false, members: Versions { candidate: Members::Count(candidate), stable: Members::Count(stable) } })])
    };
    assert_eq!(cluster(0, 10).actions(both(50)?), [Action::Scale { place: &"cluster", version: Version::Candidate, copies: 2 }]);
    assert_eq!(cluster(2, 10).actions(both(50)?), [Action::Scale { place: &"cluster", version: Version::Stable, copies: 8 }]);
    assert_eq!(cluster(5, 7).actions(both(50)?), []);
    Ok(())
}

// --- [THREE_VERSIONS]

#[test]
fn copies_of_a_superseded_release_leave_first() -> Result<(), WeightError> {
    let place = superseded(&Place { members: Versions { candidate: Members::Each(members(State::Serving, [5, 6])), stable: Members::Each(members(State::Serving, 1..5)) }, ..stable(4, None, []) });
    let newer = hosts(4, 4, [("web", place)]);
    assert_eq!(newer.actions(both(25)?), [Action::Start { place: &"web", version: Version::Candidate }, Action::Drain(&5), Action::Drain(&6)]);
    assert_eq!(counts(&rounds(newer, both(25)?)), [(0, 6), (1, 4)]);
    Ok(())
}

#[test]
fn copies_of_a_superseded_release_serve_until_the_others_took_their_places() -> Result<(), WeightError> {
    let place = superseded(&Place { members: Versions { candidate: Members::Each(members(State::Serving, 5..8)), stable: Members::Each(members(State::Serving, [1])) }, ..stable(4, Some(0), []) });
    let followed = rounds(hosts(4, 4, [("web", place)]), both(25)?);
    assert_eq!(followed.iter().map(|workload| workload.serving().total()).min(), Some(3));
    assert_eq!(counts(&followed).last(), Some(&(1, 3)));
    assert!(followed.last().is_some_and(|last| last.places.values().all(|place| !is_superseded(&place.members.stable))), "{followed:?}");
    Ok(())
}

#[test]
fn a_draining_copy_of_a_superseded_release_does_not_come_back() {
    let draining = Member { id: 2, state: State::Draining, is_busy: false, is_superseded: true };
    let place = |room| {
        let members = Versions { candidate: Members::Each(Vec::new()), stable: Members::Each([members(State::Serving, [1]), vec![draining.clone()]].concat()) };
        hosts(2, 2, [("web", Place { members, ..stable(2, room, []) })])
    };
    assert_eq!(place(None).actions(Split::Stable), [Action::Start { place: &"web", version: Version::Stable }]);
    assert_eq!(place(Some(0)).actions(Split::Stable), [Action::Stop(&2)]);
}

#[test]
fn former_copies_leave_once_their_successor_is_complete() {
    let place = || completed(&Place { members: Versions { candidate: Members::Each(members(State::Serving, 5..9)), stable: Members::Each(members(State::Serving, 1..5)) }, ..stable(4, None, []) });
    assert_eq!(counts(&rounds(hosts(4, 4, [("web", place())]), Split::Stable)), [(4, 4), (0, 4)]);
    let removed = Place { members: Versions { candidate: Members::Each(members(State::Serving, 1..5)), stable: Members::Each(Vec::new()) }, ..stable(4, None, []) };
    let removed = Workload { only: Some(Version::Candidate), ..hosts(4, 4, [("web", removed)]) };
    assert_eq!(counts(&rounds(removed, Split::Stable)), [(4, 0), (0, 0)], "a program that the current version lacks");
}

// --- [VISITORS]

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
    #[case] copies: (u32, u32),
    #[case] split: Result<Split, WeightError>,
    #[case] visitors: (Option<u32>, Option<u32>),
) -> Result<(), WeightError> {
    let (candidate, former) = (0..copies.0, 100..100 + copies.1);
    let place = Place { members: Versions { candidate: Members::Each(members(State::Serving, candidate)), stable: Members::Each(members(State::Serving, former)) }, ..stable(desired, None, []) };
    let weights = hosts(desired, desired, [("web", place)]).weights(split?);
    let millionths = |weight: Option<Weight>| weight.map(NonZero::<u32>::from).map(NonZero::get);
    assert_eq!((millionths(weights.candidate), millionths(weights.stable)), visitors);
    Ok(())
}

// --- [LAWS]

#[property_test]
fn no_change_loses_copies_or_visitors_and_every_split_is_reached(
    #[strategy = workloads()] workload: Workload<&'static str, u32>,
    #[strategy = vec((splits(), changes(), 0..6_usize), 1..6)] played: Vec<(Split, Change, usize)>,
) {
    let mut workload = workload;
    let counted = |copies: usize| u32::try_from(copies).map_or(f64::INFINITY, f64::from);
    for (split, change, interrupted) in played {
        workload = changed(workload, &change);
        let followed = rounds(workload, split);
        let capacity = |place: &Place<u32>| place.room.map_or(100, |room| place.desired + room);
        for round in &followed {
            let named = round.actions(split).into_iter().filter_map(|action| match action {
                Action::Resume(id) | Action::Drain(id) | Action::Stop(id) => Some(*id),
                Action::Start { .. } | Action::Scale { .. } => None,
            });
            prop_assert!(named.collect_vec().iter().all_unique(), "a copy gets two actions in {round:?}");
            let (Versions { candidate, stable }, weights) = (round.serving(), round.weights(split));
            for (weight, copies) in [(weights.candidate, candidate), (weights.stable, stable)] {
                let carried = weight.map_or(0.0, f64::from) * counted(round.desired.min(candidate + stable));
                prop_assert!(carried <= counted(copies) + 1.0e-4, "{copies} copies carry {carried} of {round:?}");
            }
        }
        for (before, after) in followed.iter().tuple_windows() {
            let (places, room) = (stayed(before, after), before.places.values().map(capacity).sum::<usize>());
            let [earlier, left] = [places.iter().map(|(serving, _)| serving).sum::<usize>(), places.iter().map(|(_, left)| left).sum::<usize>()];
            let vacated = iter::zip(before.places.values(), &places).filter(|(_, (serving, left))| left < serving).collect_vec();
            let is_replaced = matches!(vacated[..], [(place, (serving, left))] if place.is_exclusive || serving - left == 1);
            prop_assert!(left == earlier || left >= before.desired || (is_replaced && room > 0 && after.serving().total() == left), "{left} of {earlier} copies stay in {before:?}");
            prop_assert!(left == earlier || split == Split::Stable || earlier >= before.desired || room >= before.desired, "a step takes a copy while places are missing in {before:?}");
            prop_assert!(after.serving().total() <= earlier.max(before.desired + before.surge), "too many copies in {after:?}");
        }
        prop_assert!(followed.last().is_some_and(|last| last.actions(split).is_empty()), "{split:?} never ends");
        let Some(last) = followed.last() else { break };
        let has_room = last.places.values().map(capacity).sum::<usize>() >= last.desired;
        if has_room && last.places.values().all(|place| !place.is_exclusive) {
            prop_assert!(last.places.values().all(|place| !is_superseded(&place.members.stable)), "a superseded copy stays in {last:?}");
            prop_assert!(split != Split::Stable || last.serving() == Versions { candidate: 0, stable: last.desired }, "{last:?}");
            prop_assert!(split != Split::Both(Weight::WHOLE) || last.serving().candidate == last.desired, "{last:?}");
        }
        workload = followed.into_iter().take(interrupted + 1).next_back().unwrap_or_else(|| hosts(0, 0, []));
    }
}
