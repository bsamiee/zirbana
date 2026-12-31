#![feature(default_field_values)]

use core::iter;

use zirbana_rollouts::copies::{Action, Member, Place, Split, Standing, State, Version, Versions, Weight, WeightError, Workload};

// --- [MODULES] -------------------------------------------------------------------------

mod autoscaling;
mod copies;
mod rollout;

// --- [VALUES] --------------------------------------------------------------------------

const BOTH: [Version; 2] = [Version::Candidate, Version::Stable];

// --- [TYPES] ---------------------------------------------------------------------------

#[derive(Debug, Clone)]
struct Replica {
    place: &'static str,
    version: Version,
    member: Member<u32>,
}

impl Replica {
    const fn serves(&self) -> bool { matches!(self.member.state, State::Serving | State::Ready) }
}

#[derive(Debug, Clone)]
struct Program {
    declared: Workload<&'static str, u32>,
    replicas: Vec<Replica>,
}

impl Program {
    fn workload(&self) -> Workload<&'static str, u32> {
        let places = self.declared.places.iter().map(|(&key, place)| {
            let members = |version: Version| {
                let present = self.replicas.iter().filter(|replica| (replica.place, replica.version) == (key, version));
                present.map(|replica| replica.member.clone()).collect()
            };
            (key, Place { members: Versions::from_fn(members), ..*place })
        });
        Workload { places: places.collect(), ..self.declared }
    }

    fn capacity(&self) -> usize { self.declared.places.values().map(capacity).sum() }

    fn has_room(&self) -> bool { self.capacity() >= self.declared.desired }

    // --- [ROUNDS]

    fn round(&self, split: Split) -> (usize, Self) {
        let workload = self.workload();
        let actions = workload.actions(split);
        let state = |member: &Member<u32>| {
            let asked = [(Action::Resume(&member.id), State::Ready), (Action::Drain(&member.id), State::Draining), (Action::Stop(&member.id), State::Stopped)];
            let reached = if member.state == State::Ready { State::Serving } else { member.state };
            asked.into_iter().find_map(|(action, state)| actions.contains(&action).then_some(state)).unwrap_or(reached)
        };
        let present = self.replicas.iter().map(|replica| Replica { member: Member { state: state(&replica.member), ..replica.member }, ..*replica });
        let next = self.replicas.iter().map(|replica| replica.member.id + 1).max().unwrap_or_default();
        let places = actions.iter().filter_map(|action| if let Action::Start { place, version } = *action { Some((*place, version)) } else { None });
        let started = iter::zip(next.., places).map(|(id, (place, version))| Replica { place, version, member: member(State::Ready, id) });
        (actions.len(), Self { declared: self.declared.clone(), replicas: present.chain(started).collect() })
    }

    fn rounds(self, split: Split) -> Vec<Self> {
        let following = |program: &Self| {
            let (asked, after) = program.round(split);
            let is_over = asked == 0 && program.replicas.iter().all(|replica| replica.member.state != State::Ready);
            (!is_over).then_some(after)
        };
        iter::successors(Some(self), following).take(200).collect()
    }

    // --- [CHANGES]

    fn declaring(self, declared: Workload<&'static str, u32>) -> Self {
        let replicas = self.replicas.into_iter().filter(|replica| declared.places.contains_key(replica.place)).collect();
        Self { declared: Workload { only: self.declared.only, ..declared }, replicas }
    }

    fn superseded(self) -> Self { self.turned(|version, standing| (Version::Stable, if version == Version::Candidate { Standing::Superseded } else { standing })) }

    fn completed(self) -> Self {
        let taken = self.turned(|version, _| (if version == Version::Candidate { Version::Stable } else { Version::Candidate }, Standing::Current));
        Self { declared: Workload { only: None, ..taken.declared }, ..taken }
    }

    fn returned(self) -> Self { self.turned(|version, standing| (if standing == Standing::Superseded { Version::Candidate } else { version }, Standing::Current)) }

    fn turned(self, turn: impl Fn(Version, Standing) -> (Version, Standing)) -> Self {
        let turned = |replica: Replica| {
            let (version, standing) = turn(replica.version, replica.member.standing);
            Replica { version, member: Member { standing, ..replica.member }, ..replica }
        };
        Self { replicas: self.replicas.into_iter().map(turned).collect(), ..self }
    }
}

// --- [OPERATIONS] ----------------------------------------------------------------------

fn capacity(place: &Place<u32>) -> usize { place.capacity().unwrap_or(100) }

// --- [FIXTURES] ------------------------------------------------------------------------

fn percent(part: u8) -> Result<Weight, WeightError> { Weight::try_from(f64::from(part) / 100.0) }

const fn member(state: State, id: u32) -> Member<u32> { Member { id, state, is_busy: id % 3 == 2, .. } }

fn members(state: State, ids: impl IntoIterator<Item = u32>) -> Vec<Member<u32>> { ids.into_iter().map(|id| member(state, id)).collect() }

fn serving(ids: impl IntoIterator<Item = u32>) -> Vec<Member<u32>> { members(State::Serving, ids) }

const fn place(desired: usize, room: Option<usize>, candidate: Vec<Member<u32>>, stable: Vec<Member<u32>>) -> Place<u32> {
    Place { desired, room, is_exclusive: false, members: Versions { candidate, stable } }
}

fn fleet(desired: usize, surge: usize, places: impl IntoIterator<Item = (&'static str, Place<u32>)>) -> Workload<&'static str, u32> {
    Workload { desired, surge, only: None, places: places.into_iter().collect() }
}
