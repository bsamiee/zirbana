#![feature(default_field_values)]

use core::iter;

use zirbana_rollouts::copies::{Action, Member, Members, Place, Split, State, Version, Versions, Weight, WeightError, Workload};

// --- [MODULES] -------------------------------------------------------------------------

mod autoscaling;
mod copies;
mod rollout;

// --- [TYPES] ---------------------------------------------------------------------------

#[derive(Debug, Clone)]
enum Change {
    Count(usize),
    Room(Option<&'static str>, usize, Option<usize>),
    Loss(&'static str),
    NewerRelease,
    Completion,
    Return,
}

// --- [OPERATIONS] ----------------------------------------------------------------------

fn percent(part: u8) -> Result<Weight, WeightError> { Weight::try_from(f64::from(part) / 100.0) }

fn both(part: u8) -> Result<Split, WeightError> { percent(part).map(Split::Both) }

// --- [FLEETS]

fn members(state: State, ids: impl IntoIterator<Item = u32>) -> Vec<Member<u32>> { ids.into_iter().map(|id| Member { id, state, is_busy: false, is_superseded: false }).collect() }

fn serving(ids: impl IntoIterator<Item = u32>) -> Vec<Member<u32>> { members(State::Serving, ids) }

const fn place(desired: usize, room: Option<usize>, candidate: Vec<Member<u32>>, stable: Vec<Member<u32>>) -> Place<u32> {
    Place { desired, room, is_exclusive: false, members: Versions { candidate: Members::Each(candidate), stable: Members::Each(stable) } }
}

fn hosts(desired: usize, surge: usize, places: impl IntoIterator<Item = (&'static str, Place<u32>)>) -> Workload<&'static str, u32> {
    Workload { desired, surge, only: None, places: places.into_iter().collect() }
}

const fn each(members: &Members<u32>) -> &[Member<u32>] {
    match members {
        Members::Count(_) => &[],
        Members::Each(members) => members.as_slice(),
    }
}

fn capacity(place: &Place<u32>) -> usize { place.room.map_or(100, |room| place.desired + room) }

// --- [ROUNDS]

fn edited(workload: &Workload<&'static str, u32>, edit: impl Fn(&'static str, &Place<u32>) -> Option<Place<u32>>) -> Workload<&'static str, u32> {
    Workload { places: workload.places.iter().filter_map(|(&key, place)| Some((key, edit(key, place)?))).collect(), ..*workload }
}

fn carried_out(workload: &Workload<&'static str, u32>, actions: &[Action<'_, &'static str, u32>]) -> Workload<&'static str, u32> {
    let next = workload.places.values().flat_map(|place| place.members.both()).flat_map(each).map(|member| member.id + 1).max().unwrap_or_default();
    let state = |member: &Member<u32>| {
        let ordered = [(Action::Resume(&member.id), State::Serving), (Action::Drain(&member.id), State::Draining), (Action::Stop(&member.id), State::Stopped)];
        ordered.into_iter().find_map(|(action, state)| actions.contains(&action).then_some(state)).unwrap_or(member.state)
    };
    edited(workload, |key, place| {
        let after = |version: Version| {
            let started = iter::zip(next.., actions).filter(|(_, action)| **action == Action::Start { place: &key, version }).map(|(id, _)| id);
            Members::Each(each(&place.members[version]).iter().map(|member| Member { state: state(member), ..*member }).chain(serving(started)).collect())
        };
        Some(Place { members: Versions::from_fn(after), ..*place })
    })
}

fn rounds(workload: Workload<&'static str, u32>, split: Split) -> Vec<Workload<&'static str, u32>> {
    let following = |workload: &Workload<&'static str, u32>| {
        let actions = workload.actions(split);
        (!actions.is_empty()).then(|| carried_out(workload, &actions))
    };
    iter::successors(Some(workload), following).take(200).collect()
}

fn changed(workload: &Workload<&'static str, u32>, change: &Change) -> Workload<&'static str, u32> {
    let marked = |members: &[Member<u32>], is_superseded: bool| members.iter().map(|member| Member { is_superseded, ..*member }).collect::<Vec<_>>();
    let divided = |divide: &dyn Fn([&[Member<u32>]; 2]) -> [Vec<Member<u32>>; 2]| {
        edited(workload, |_, Place { desired, room, is_exclusive, members }| {
            let [candidate, stable] = divide(members.both().map(each));
            Some(Place { is_exclusive: *is_exclusive, ..place(*desired, *room, candidate, stable) })
        })
    };
    match *change {
        Change::Count(desired) => Workload { desired, ..workload.clone() },
        Change::Room(meant, desired, room) => edited(workload, |key, place| {
            let (desired, room) = if meant.is_none_or(|meant| meant == key) { (desired, room) } else { (place.desired, place.room) };
            Some(Place { desired, room, ..place.clone() })
        }),
        Change::Loss(lost) => edited(workload, |key, place| (key != lost).then(|| place.clone())),
        Change::NewerRelease => divided(&|[candidate, stable]| [Vec::new(), [stable, &marked(candidate, true)].concat()]),
        Change::Completion => divided(&|[candidate, stable]| [marked(stable, false), candidate.to_vec()]),
        Change::Return => divided(&|[candidate, stable]| {
            let (superseded, current) = stable.iter().cloned().partition::<Vec<_>, _>(|member| member.is_superseded);
            [[candidate, &marked(&superseded, false)].concat(), current]
        }),
    }
}
