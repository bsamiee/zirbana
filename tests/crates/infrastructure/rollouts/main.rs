#![feature(default_field_values)]

use core::iter;
use std::collections::BTreeMap;

use zirbana_rollouts::copies::{Action, Member, Members, Place, Split, State, Version, Versions, Weight, WeightError, Workload};

// --- [MODULES] -------------------------------------------------------------------------

mod autoscaling;
mod copies;
mod rollout;

// --- [OPERATIONS] ----------------------------------------------------------------------

fn both(percent: u8) -> Result<Split, WeightError> { Weight::try_from(f64::from(percent) / 100.0).map(Split::Both) }

fn members(state: State, ids: impl IntoIterator<Item = u32>) -> Vec<Member<u32>> { ids.into_iter().map(|id| Member { id, state, is_busy: false, is_superseded: false }).collect() }

fn stable(desired: usize, room: Option<usize>, ids: impl IntoIterator<Item = u32>) -> Place<u32> {
    Place { desired, room, is_exclusive: false, members: Versions { candidate: Members::Each(Vec::new()), stable: Members::Each(members(State::Serving, ids)) } }
}

fn hosts(desired: usize, surge: usize, places: impl IntoIterator<Item = (&'static str, Place<u32>)>) -> Workload<&'static str, u32> {
    Workload { desired, surge, only: None, places: places.into_iter().collect() }
}

fn carried_out(workload: &Workload<&'static str, u32>, actions: &[Action<'_, &'static str, u32>]) -> Workload<&'static str, u32> {
    let singles =
        workload.places.values().flat_map(|place| [&place.members.candidate, &place.members.stable]).filter_map(|members| if let Members::Each(members) = members { Some(members) } else { None });
    let first = singles.flatten().map(|member| member.id + 1).max().unwrap_or_default();
    let after = |key: &'static str, version: Version, members: &Members<u32>| match members {
        Members::Count(serving) => {
            let scaled = actions.iter().find_map(|action| if let Action::Scale { place, version: scaled, copies } = action { (**place == key && *scaled == version).then_some(*copies) } else { None });
            Members::Count(scaled.unwrap_or(*serving))
        }
        Members::Each(members) => {
            let changed = members.iter().map(|member| {
                let state = actions.iter().find_map(|action| match action {
                    Action::Resume(id) if **id == member.id => Some(State::Serving),
                    Action::Drain(id) if **id == member.id => Some(State::Draining),
                    Action::Stop(id) if **id == member.id => Some(State::Stopped),
                    Action::Resume(_) | Action::Drain(_) | Action::Stop(_) | Action::Start { .. } | Action::Scale { .. } => None,
                });
                Member { state: state.unwrap_or(member.state), ..*member }
            });
            let started = iter::zip(first.., actions).filter(|(_, action)| matches!(action, Action::Start { place, version: started } if **place == key && *started == version));
            Members::Each(changed.chain(started.map(|(id, _)| Member { id, state: State::Serving, is_busy: false, is_superseded: false })).collect())
        }
    };
    let places = workload.places.iter().map(|(&key, place)| {
        let members = Versions { candidate: after(key, Version::Candidate, &place.members.candidate), stable: after(key, Version::Stable, &place.members.stable) };
        (key, Place { members, ..*place })
    });
    Workload { places: places.collect::<BTreeMap<_, _>>(), ..*workload }
}

fn rounds(workload: Workload<&'static str, u32>, split: Split) -> Vec<Workload<&'static str, u32>> {
    let following = |workload: &Workload<&'static str, u32>| {
        let actions = workload.actions(split);
        (!actions.is_empty()).then(|| carried_out(workload, &actions))
    };
    iter::successors(Some(workload), following).take(200).collect()
}

fn superseded(place: &Place<u32>) -> Place<u32> {
    let former = match (&place.members.candidate, &place.members.stable) {
        (Members::Each(open), Members::Each(current)) => Members::Each(current.iter().cloned().chain(open.iter().map(|member| Member { is_superseded: true, ..*member })).collect()),
        (Members::Count(open), Members::Count(current)) => Members::Count(open + current),
        (Members::Count(_), Members::Each(_)) | (Members::Each(_), Members::Count(_)) => place.members.stable.clone(),
    };
    Place { members: Versions { candidate: emptied(&place.members.candidate), stable: former }, ..*place }
}

fn completed(place: &Place<u32>) -> Place<u32> {
    let former = match &place.members.stable {
        Members::Count(serving) => Members::Count(*serving),
        Members::Each(members) => Members::Each(members.iter().map(|member| Member { is_superseded: false, ..*member }).collect()),
    };
    Place { members: Versions { candidate: former, stable: place.members.candidate.clone() }, ..*place }
}

const fn emptied(members: &Members<u32>) -> Members<u32> {
    match members {
        Members::Count(_) => Members::Count(0),
        Members::Each(_) => Members::Each(Vec::new()),
    }
}

fn is_unshared(place: &Place<u32>) -> bool {
    let is_running = |members: &Members<u32>| match members {
        Members::Count(serving) => *serving > 0,
        Members::Each(members) => members.iter().any(|member| member.state != State::Stopped),
    };
    !is_running(&place.members.candidate) || !is_running(&place.members.stable)
}
