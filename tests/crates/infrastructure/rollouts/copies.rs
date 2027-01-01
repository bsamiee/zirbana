use core::cmp::Ordering;
use core::num::NonZero;
use core::{assert_matches, convert, iter};

use itertools::Itertools;
use proptest::collection::{btree_map, vec};
use proptest::prelude::{Just, ProptestConfig, Strategy, TestCaseError, prop_assert, prop_assert_eq};
use proptest::{option, prop_oneof, property_test, sample};
use rstest::rstest;
use zirbana_rollouts::copies::{Action, Member, Place, Split, Standing, State, Version, Versions, Weight, WeightError, Workload};

use crate::{BOTH, Program, Replica, capacity, fleet, member, members, percent, place, serving};

// --- [OPERATIONS] ----------------------------------------------------------------------

pub(crate) fn loses_nothing(before: &Program, split: Split) -> Result<(), TestCaseError> {
    let (asked, after) = before.round(split);
    let pairs = iter::zip(&before.replicas, &after.replicas).collect_vec();
    let started = after.replicas.iter().skip(pairs.len()).collect_vec();
    let moved = |serves: [bool; 2]| pairs.iter().filter(|(was, is)| [was.serves(), is.serves()] == serves).map(|(was, _)| *was).collect_vec();
    let [left, stayed, resumed] = [[true, false], [true, true], [false, true]].map(moved);
    let ended = pairs.iter().filter(|(was, is)| (was.member.state, is.member.state) == (State::Draining, State::Stopped)).map(|(was, _)| *was).collect_vec();
    prop_assert_eq!(asked, left.len() + resumed.len() + ended.len() + started.len(), "a copy gets two actions");

    let Workload { desired, surge, only, .. } = before.declared;
    for (&key, place) in &before.declared.places {
        let running = |program: &Program| program.replicas.iter().filter(|copy| copy.place == key && copy.member.state != State::Stopped).map(|copy| copy.version).collect_vec();
        let here = |copies: &[&Replica]| copies.iter().filter(|copy| copy.place == key).count();
        let (earlier, later, ended) = (running(before).len(), running(&after), here(&ended));
        prop_assert!(later.len() <= capacity(place).max(earlier), "a copy starts without room at {key}");
        prop_assert!(!place.is_exclusive || later.iter().all_equal(), "versions that exclude each other share {key}");
        prop_assert!(ended == 0 || place.is_exclusive || later.len() + ended >= capacity(place), "a copy ends early beside free room at {key}");
        prop_assert!(capacity(place) > 0 || here(&resumed) + ended == 0, "a copy at the silent {key} is not left alone");
    }
    let idle = pairs.iter().filter(|(was, is)| !was.serves() && was.member.standing == Standing::Current && was.member.state == is.member.state).map(|(was, _)| (was.place, was.version)).collect_vec();
    prop_assert!(!started.iter().any(|new| idle.contains(&(new.place, new.version))), "a copy starts beside one that could serve again");
    prop_assert!(only.is_some() || started.iter().all(|new| split.versions().contains(&new.version)), "a copy of a version that leaves starts");

    let needed = if (split, only) == (Split::Stable, Some(Version::Candidate)) { 0 } else { desired };
    let (earlier, room, stay, arriving) = (left.len() + stayed.len(), before.capacity(), stayed.len(), resumed.len() + started.len());
    prop_assert!(left.is_empty() || stay >= needed || room > 0 && left.len() == 1, "{stay} of {earlier} copies stay");
    prop_assert!(left.is_empty() || split == Split::Stable || earlier.max(room) >= needed, "a step takes a copy while places are missing");
    prop_assert!(stay + arriving <= earlier.max(needed + surge), "{} copies are too many", stay + arriving);

    let visited = Versions::from_fn(|version| before.replicas.iter().filter(|copy| copy.version == version && copy.member.state == State::Serving).count());
    let gone = left.iter().filter(|copy| copy.member.state == State::Serving).count();
    let is_return = split == Split::Stable && only != Some(Version::Stable);
    prop_assert!(is_return || gone == 0 || visited.total() == earlier || visited.total() - gone >= desired, "a copy leaves before visitors reach enough others");

    let (weights, carried, whole) = (before.workload().weights(split), desired.min(visited.total()), millionths(Weight::WHOLE));
    let part = Versions::from_fn(|version| weights[version].map_or(0, millionths));
    let spare = BOTH.map(|version| (visited[version] * whole + carried).checked_sub(part[version] * carried));
    let [Some(candidate), Some(stable)] = spare else { return Err(TestCaseError::fail("a version gets more than its copies carry")) };
    let declared = if let Split::Both(weight) = split { millionths(weight) } else { 0 };
    prop_assert!(carried == 0 || part.candidate == declared || candidate.min(stable) <= 2 * carried, "both versions have room, and neither gets its part");
    Ok(())
}

fn reaches(split: Split, followed: &[Program]) -> Result<(), TestCaseError> {
    let Some(last) = followed.last() else { return Ok(()) };
    let Workload { desired, surge, only, .. } = last.declared;
    let Versions { candidate, stable } = last.workload().serving();
    prop_assert_eq!(last.round(split).0, 0, "{:?} never ends", split);
    let fills = last.declared.places.iter().map(|(&key, place)| last.replicas.iter().filter(|copy| copy.place == key && copy.serves()).count().cmp(&capacity(place))).collect_vec();
    let is_shared = last.declared.places.values().all(|place| !place.is_exclusive);
    prop_assert!(!(is_shared && fills.contains(&Ordering::Greater) && fills.contains(&Ordering::Less)), "a copy without a place stays beside free room in {last:?}");

    let expected = match (split, only) {
        _ if !last.has_room() => (candidate, stable),
        (Split::Stable, Some(Version::Candidate)) => (0, 0),
        (Split::Stable, None) | (_, Some(Version::Stable)) => (0, desired),
        (Split::Both(_), Some(Version::Candidate)) => (desired, 0),
        (Split::Both(weight), None) if weight == Weight::WHOLE => (desired, stable),
        (Split::Both(weight), None) if is_shared => {
            let most = last.capacity().min(desired + surge);
            let part = (desired * millionths(weight)).div_ceil(millionths(Weight::WHOLE)).min(most.saturating_sub(1));
            (part, desired.min(most - part))
        }
        (Split::Both(_), None) => (candidate, stable),
    };
    prop_assert_eq!((candidate, stable), expected, "{:?} ends with {:?}", split, last);
    if last.has_room() && is_shared {
        let is_shown = |plan: Versions<usize>| plan.candidate == candidate && (plan.stable == stable || split == Split::Both(Weight::WHOLE));
        prop_assert!(followed.iter().all(|round| is_shown(round.workload().outlook(split).copies)), "a plan shows other copies than those of {last:?}");
        prop_assert!(!last.replicas.iter().any(|copy| copy.member.standing == Standing::Superseded && copy.serves()), "a superseded copy stays in {last:?}");
    }
    Ok(())
}

fn millionths(weight: Weight) -> usize { NonZero::<u32>::from(weight).get() as usize }

// --- [FIXTURES] ------------------------------------------------------------------------

pub(crate) fn declarations() -> impl Strategy<Value = Workload<&'static str, u32>> {
    let room = prop_oneof![Just((0_usize, Some(0_usize))), (0..5_usize).prop_map(|desired| (desired, None)), (0..5_usize, (0..5_usize).prop_map(Some))];
    (0..12_usize, 0..10_usize, btree_map(sample::select(vec!["a", "b", "c", "d"]), room, 1..5)).prop_map(|(desired, surge, places)| {
        let places = places.into_iter().map(|(key, (desired, room))| (key, Place { is_exclusive: key > "b", ..place(desired, room, vec![], vec![]) }));
        fleet(desired, surge, places)
    })
}

fn splits() -> impl Strategy<Value = Split> { prop_oneof![1 => Just(Split::Stable), 1 => Just(Split::Both(Weight::WHOLE)), 4 => (1..=100_u8).prop_filter_map("a weight", |part| both(part).ok())] }

fn both(part: u8) -> Result<Split, WeightError> { percent(part).map(Split::Both) }
fn exclusive(desired: usize, ids: impl IntoIterator<Item = u32>) -> Place<u32> { Place { is_exclusive: true, ..place(desired, Some(0), vec![], serving(ids)) } }

fn outdated(surge: usize, web: Place<u32>) -> Workload<&'static str, u32> {
    let stable = web.members.stable.into_iter().map(|copy| Member { standing: if copy.id == 1 { Standing::Outdated } else { copy.standing }, ..copy }).collect();
    fleet(2, surge, [("full", place(0, Some(0), vec![], vec![])), ("web", Place { members: Versions { stable, ..web.members }, ..web })])
}

// --- [TESTS] ---------------------------------------------------------------------------

#[rstest]
#[case::two_copies_less_of_a_cluster_that_has_one_name_for_all(
    fleet(10, 2, [("cluster", place(10, Some(2), vec![member(State::Serving, 0); 2], vec![member(State::Serving, 1); 10]))]),
    &[Action::Drain(&1), Action::Drain(&1)],
    both(50)
)]
#[case::the_part_of_each_place_before_any_gets_more(
    fleet(4, 0, [("a", place(1, None, vec![], vec![])), ("b", place(3, None, vec![], vec![]))]),
    &["b", "b", "a", "b"].each_ref().map(|place| Action::Start { place, version: Version::Stable })
)]
#[case::superseded_copies_first_then_those_without_a_place_then_idle_ones_where_most_run(
    fleet(2, 2, [
        ("cordoned", place(0, Some(0), vec![], serving([1]))),
        ("near", place(1, Some(3), vec![], serving([6]))),
        ("web", place(1, Some(3), vec![], serving(2..6).into_iter().map(|copy| Member { standing: if copy.id == 5 { Standing::Superseded } else { copy.standing }, ..copy }).collect())),
    ]),
    &[Action::Drain(&5), Action::Drain(&1), Action::Drain(&3), Action::Drain(&4)]
)]
#[case::every_new_copy_in_a_return_though_no_visitor_reaches_the_former_ones(
    fleet(2, 0, [("web", place(2, Some(2), serving([1, 2]), members(State::Ready, [3, 4])))]),
    &[Action::Drain(&1), Action::Drain(&2)]
)]
#[case::one_new_copy_in_a_return_from_more_than_fit(fleet(4, 0, [("web", place(3, Some(0), serving([1, 3, 4, 6]), vec![]))]), &[Action::Drain(&1)])]
#[case::the_copy_whose_place_the_next_version_takes_and_not_the_one_elsewhere(
    fleet(1, 1, [("data", exclusive(0, [1])), ("web", exclusive(1, [2]))]),
    &[Action::Drain(&2)],
    Ok(Split::Both(Weight::WHOLE))
)]
#[case::no_copy_of_a_step_where_one_place_has_either_version(fleet(1, 1, [("web", Place { room: Some(1), ..exclusive(1, [1]) })]), &[], both(50))]
#[case::the_next_version_where_a_process_moves_to(
    fleet(2, 2, [("data", exclusive(0, [1])), ("web", exclusive(2, []))]),
    &[Action::Start { place: &"web", version: Version::Candidate }],
    both(50)
)]
#[case::the_former_copies_of_a_step_but_the_last_one_though_none_has_a_place(
    fleet(1, 2, [("cordoned", place(0, Some(0), vec![], serving([1, 4]))), ("web", Place { is_exclusive: true, ..place(2, Some(0), serving([3]), vec![]) })]),
    &[Action::Drain(&1)],
    both(50)
)]
#[case::the_copy_that_still_drains_and_no_new_one_elsewhere(
    fleet(1, 1, [("a", place(1, Some(1), vec![], vec![])), ("web", place(1, Some(1), vec![], members(State::Draining, [1])))]),
    &[Action::Resume(&1)]
)]
#[case::a_successor_beside_an_outdated_copy(outdated(1, place(2, Some(1), vec![], serving([1, 2]))), &[Action::Start { place: &"web", version: Version::Stable }])]
#[case::no_successor_without_a_surge(outdated(0, place(2, None, vec![], serving([1, 2]))), &[])]
#[case::no_successor_without_room(outdated(2, place(2, Some(0), vec![], serving([1, 2]))), &[])]
#[case::no_successor_where_copies_exclude_each_other(outdated(2, Place { room: Some(1), ..exclusive(2, [1, 2]) }), &[])]
fn a_round_asks_for(
    #[case] program: Workload<&'static str, u32>,
    #[case] expected: &[Action<'_, &'static str, u32>],
    #[case(default(Ok(Split::Stable)))] split: Result<Split, WeightError>,
) -> Result<(), WeightError> {
    assert_eq!(program.actions(split?), expected);
    Ok(())
}

#[rstest]
fn a_weight_is_a_part_of_the_whole(#[values(0.0, 1.0e-9, 1.1, f64::NAN)] fraction: f64) {
    assert_matches!(Weight::try_from(fraction), Err(_));
}

#[property_test(config = ProptestConfig::with_cases(1_024))]
fn no_change_loses_copies_or_visitors_and_every_split_is_reached(
    #[strategy = declarations()] declared: Workload<&'static str, u32>,
    #[strategy = option::weighted(0.3, sample::select(&BOTH))] only: Option<Version>,
    #[strategy = vec((splits(), option::of(declarations()), sample::select(vec![convert::identity::<Program>, Program::superseded, Program::completed]), 0..6_usize), 1..8)] played: Vec<(
        Split,
        Option<Workload<&'static str, u32>>,
        fn(Program) -> Program,
        usize,
    )>,
) {
    let absent = Program { declared: Workload { only, ..declared }, replicas: vec![] };
    played.into_iter().try_fold(absent, |program, (split, declared, turn, interrupted)| {
        let followed = turn(declared.into_iter().fold(program, Program::declaring)).rounds(split);
        followed.iter().try_for_each(|round| loses_nothing(round, split).map_err(|broken| TestCaseError::fail(format!("{broken} in {round:?}"))))?;
        reaches(split, &followed)?;
        followed.into_iter().take(interrupted + 1).next_back().ok_or_else(|| TestCaseError::fail("no round"))
    })?;
}
