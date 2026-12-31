use core::cmp::Reverse;
use core::iter;
use core::num::NonZero;
use core::ops::{Index, RangeInclusive};
use std::collections::BTreeMap;

use itertools::Itertools;
use serde::{Deserialize, Serialize};

// --- [TYPES] ---------------------------------------------------------------------------

// --- [VERSIONS]

#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub enum Version {
    Candidate,
    Stable,
}

impl Version {
    const BOTH: [Self; 2] = [Self::Candidate, Self::Stable];

    const fn other(self) -> Self {
        match self {
            Self::Candidate => Self::Stable,
            Self::Stable => Self::Candidate,
        }
    }
}

#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct Versions<T> {
    pub candidate: T,
    pub stable: T,
}

impl<T> Versions<T> {
    pub fn from_fn(value: impl Fn(Version) -> T) -> Self { Self { candidate: value(Version::Candidate), stable: value(Version::Stable) } }

    pub const fn both(&self) -> [&T; 2] { [&self.candidate, &self.stable] }
}

impl<T> Index<Version> for Versions<T> {
    type Output = T;

    fn index(&self, version: Version) -> &T {
        match version {
            Version::Candidate => &self.candidate,
            Version::Stable => &self.stable,
        }
    }
}

impl Versions<usize> {
    pub const fn total(self) -> usize { self.candidate + self.stable }
}

// --- [WEIGHTS]

#[derive(Debug, Clone, Copy, PartialEq, PartialOrd, thiserror::Error)]
#[error("a weight is above 0 and at most 1, and {0} is not")]
pub struct WeightError(f64);

#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Deserialize, Serialize, derive_more::Display, derive_more::Into)]
#[cfg_attr(feature = "schema", derive(schemars::JsonSchema), schemars(with = "f64", description = "Part of the whole, above zero and up to one.", extend("exclusiveMinimum" = 0, "maximum" = 1)))]
#[serde(try_from = "f64", into = "f64")]
#[display("{}%", f64::from(_0.get()) / 1e4)]
pub struct Weight(NonZero<u32>);

impl Weight {
    pub const WHOLE: Self = Self(const { NonZero::new(1_000_000).unwrap() });

    pub(crate) const fn of(self, copies: usize) -> usize { copies.saturating_mul(self.0.get() as usize).div_ceil(Self::WHOLE.0.get() as usize) }

    fn part(copies: usize, of: usize) -> Option<u32> { u32::try_from(copies.min(of).checked_mul(Self::WHOLE.0.get() as usize)?.checked_div(of)?).ok() }
}

impl TryFrom<f64> for Weight {
    type Error = WeightError;

    #[expect(clippy::cast_possible_truncation, clippy::cast_sign_loss, reason = "The fraction lies between zero and one")]
    fn try_from(fraction: f64) -> Result<Self, Self::Error> {
        let millionths = (0.0..=1.0).contains(&fraction).then(|| (fraction * f64::from(Self::WHOLE.0.get())).round() as u32);
        millionths.and_then(NonZero::new).map(Self).ok_or(WeightError(fraction))
    }
}

impl From<Weight> for f64 {
    fn from(Weight(millionths): Weight) -> Self { Self::from(millionths.get()) / Self::from(Weight::WHOLE.0.get()) }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Deserialize, Serialize)]
#[cfg_attr(feature = "schema", derive(schemars::JsonSchema), schemars(description = "Versions of a program that run, and the part the new one gets while both do."))]
#[serde(rename_all = "camelCase")]
pub enum Split {
    Stable,
    Both(Weight),
}

impl Split {
    pub const fn destination(self) -> Version {
        match self {
            Self::Stable => Version::Stable,
            Self::Both(_) => Version::Candidate,
        }
    }

    pub fn versions(self) -> &'static [Version] {
        match self {
            Self::Stable => &[Version::Stable],
            Self::Both(weight) if weight < Weight::WHOLE => &Version::BOTH,
            Self::Both(_) => &[Version::Candidate],
        }
    }

    fn weights(self, desired: usize, serving: Versions<usize>) -> Versions<Option<Weight>> {
        let carried = desired.min(serving.total());
        let declared = match self {
            Self::Stable => 0,
            Self::Both(Weight(millionths)) => millionths.get(),
        };
        let range = Weight::part(carried.saturating_sub(serving.stable), carried).zip(Weight::part(serving.candidate, carried));
        let candidate = range.map(|(least, most)| declared.clamp(least, most));
        let weight = |millionths| NonZero::new(millionths).map(Weight);
        Versions { candidate: candidate.and_then(weight), stable: candidate.and_then(|candidate| weight(Weight::WHOLE.0.get() - candidate)) }
    }
}

// --- [MEMBERS]

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum State {
    Serving,
    Ready,
    Draining,
    Stopped,
}

impl State {
    const SERVING: [Self; 2] = [Self::Serving, Self::Ready];
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Member<Id> {
    pub id: Id,
    pub state: State,
    pub is_busy: bool,
    pub is_superseded: bool,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Members<Id> {
    Count(usize),
    Each(Vec<Member<Id>>),
}

impl<Id> Members<Id> {
    fn serving(&self) -> usize {
        match self {
            Self::Count(serving) => *serving,
            Self::Each(_) => self.each(State::SERVING).count(),
        }
    }

    fn visited(&self) -> usize { self.serving() - self.each([State::Ready]).count() }

    fn own(&self) -> usize { self.serving() - self.each(State::SERVING).filter(|member| member.is_superseded).count() }

    fn each<const N: usize>(&self, states: [State; N]) -> impl Iterator<Item = &Member<Id>> {
        let members = match self {
            Self::Count(_) => &[][..],
            Self::Each(members) => members,
        };
        members.iter().filter(move |member| states.contains(&member.state)).sorted_by_key(|member| (!member.is_superseded, member.is_busy))
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Place<Id> {
    pub desired: usize,
    pub room: Option<usize>,
    pub is_exclusive: bool,
    pub members: Versions<Members<Id>>,
}

impl<Id> Place<Id> {
    fn capacity(&self) -> usize { self.room.map_or(usize::MAX, |room| self.desired.saturating_add(room)) }

    fn serving(&self) -> Versions<usize> { Versions::from_fn(|version| self.members[version].serving()) }

    fn own(&self) -> Versions<usize> { Versions::from_fn(|version| self.members[version].own()) }

    fn kept(&self, split: Split) -> Versions<usize> {
        let (own, first) = (self.own(), split.destination());
        Versions::from_fn(|version| {
            let left = match (version != first).then_some(own[first]) {
                None => self.capacity(),
                Some(1..) if self.is_exclusive => 0,
                Some(others) => self.capacity().saturating_sub(others),
            };
            own[version].min(left)
        })
    }

    fn departures<'workload, Key>(&'workload self, key: &'workload Key, split: Split, version: Version) -> impl Iterator<Item = Departure<'workload, Key, Id>> {
        let (serving, kept) = (self.serving(), self.kept(split)[version]);
        let members = self.members[version].each(State::SERVING).map(|member| (member.is_superseded, member.is_busy, member.state == State::Serving && !self.is_exclusive, Some(&member.id)));
        members.pad_using(serving[version], |_| (false, false, true, None)).enumerate().map(move |(index, (is_superseded, is_busy, is_visited, id))| Departure {
            standing: match (is_superseded, index < serving[version] - kept) {
                (true, _) => Standing::Superseded,
                (false, true) => Standing::Misplaced,
                (false, false) => Standing::Kept,
            },
            is_busy,
            excess: Reverse((serving.total() - index).checked_signed_diff(self.desired)),
            place: key,
            version,
            id,
            is_visited,
        })
    }
}

// --- [ACTIONS]

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum Action<'workload, Key, Id> {
    Resume(&'workload Id),
    Start { place: &'workload Key, version: Version },
    Drain(&'workload Id),
    Stop(&'workload Id),
    Scale { place: &'workload Key, version: Version, copies: usize },
}

#[derive(Clone, Copy, PartialEq, Eq, PartialOrd, Ord)]
enum Opening {
    Draining,
    Free,
    Occupied,
}

struct Arrival<'workload, Key, Id> {
    place: &'workload Key,
    opening: Opening,
    action: Action<'workload, Key, Id>,
}

#[derive(Clone, Copy, PartialEq, Eq, PartialOrd, Ord)]
enum Standing {
    Superseded,
    Misplaced,
    Kept,
}

#[derive(PartialEq, Eq, PartialOrd, Ord)]
struct Departure<'workload, Key, Id> {
    standing: Standing,
    is_busy: bool,
    excess: Reverse<Option<isize>>,
    place: &'workload Key,
    version: Version,
    id: Option<&'workload Id>,
    is_visited: bool,
}

struct Bounds {
    candidate: usize,
    stable: RangeInclusive<usize>,
    needed: usize,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Workload<Key, Id> {
    pub desired: usize,
    pub surge: usize,
    pub only: Option<Version>,
    pub places: BTreeMap<Key, Place<Id>>,
}

impl<Key: Ord, Id: Ord> Workload<Key, Id> {
    pub fn renewed(self, is_outdated: impl Fn(&Id) -> bool) -> Self {
        let has_room = self.surge > 0 && self.places.values().any(|place| place.room != Some(0));
        let places = self.places.into_iter().map(|(key, place)| {
            let is_replaced = |id: &Id| has_room && !place.is_exclusive && is_outdated(id);
            let renewed = |members: Members<Id>| match members {
                Members::Count(serving) => Members::Count(serving),
                Members::Each(members) => Members::Each(members.into_iter().map(|member| Member { is_superseded: member.is_superseded || is_replaced(&member.id), ..member }).collect()),
            };
            let Versions { candidate, stable } = place.members;
            (key, Place { members: Versions { candidate: renewed(candidate), stable: renewed(stable) }, ..place })
        });
        Self { places: places.collect(), ..self }
    }

    pub fn serving(&self) -> Versions<usize> { self.count(Place::serving) }

    fn visited(&self) -> Versions<usize> { self.count(|place| Versions::from_fn(|version| place.members[version].visited())) }

    pub fn weights(&self, split: Split) -> Versions<Option<Weight>> { split.weights(self.desired, self.visited()) }

    pub fn actions(&self, split: Split) -> Vec<Action<'_, Key, Id>> {
        let (serving, visited) = (self.serving().total(), self.visited().total());
        let returns = split == Split::Stable && self.only != Some(Version::Stable);
        let spare = if visited == serving || returns { serving } else { visited.saturating_sub(self.desired) };
        let (arrivals, departures) = self.changes(split);
        let (visited, others): (Vec<_>, Vec<_>) = departures.into_iter().partition(|departure| departure.is_visited);
        self.combined(arrivals, others.into_iter().chain(visited.into_iter().take(spare)).collect())
    }

    pub(crate) fn is_reached(&self, split: Split) -> bool {
        let (arrivals, departures) = self.changes(split);
        self.combined(arrivals, departures).is_empty()
    }

    fn changes(&self, split: Split) -> (Vec<Arrival<'_, Key, Id>>, Vec<Departure<'_, Key, Id>>) {
        let is_waiting = matches!(split, Split::Both(_)) && self.capacity() < self.desired && self.serving().total() < self.desired;
        self.round(split, !is_waiting)
    }

    fn round(&self, split: Split, may_replace: bool) -> (Vec<Arrival<'_, Key, Id>>, Vec<Departure<'_, Key, Id>>) {
        let (serving, own, kept) = (self.serving(), self.count(Place::own), self.count(|place| place.kept(split)));
        let (wanted, Bounds { candidate, stable, needed }) = (self.wanted(split), self.bounds(split));
        let moved = Versions::from_fn(|version| own[version] - kept[version]);
        let without_room = self.extent().min(wanted).saturating_sub(self.capacity());
        let placed = Versions { candidate: kept.candidate + moved.candidate.min(without_room), stable: kept.stable + moved.stable.min(without_room.saturating_sub(moved.candidate)) };
        let goal = Versions { candidate, stable: placed.stable.clamp(*stable.start(), *stable.end()) };
        let missing = Versions::from_fn(|version| goal[version].saturating_sub(placed[version]));

        let (first, second) = (split.destination(), split.destination().other());
        let allowed = wanted.saturating_add(self.surge).saturating_sub(serving.total());
        let openings = self.arrivals(split, first, missing[first], &[]);
        let is_closed = openings.len() < missing[first];
        let entering = openings.into_iter().take(allowed).collect_vec();
        let following = self.arrivals(split, second, missing[second].min(allowed.saturating_sub(entering.len())), &entering);
        let arrivals = iter::chain(entering, following).collect_vec();

        let surplus = |version: Version| serving[version] - own[version] + own[version].saturating_sub(goal[version]);
        let (spare, least) = (serving.total().saturating_sub(wanted), Versions { candidate, stable: *stable.start() });
        let is_vacated = |place: &Place<Id>| {
            let here = place.serving();
            place.is_exclusive && place.capacity() > 0 && here[first] == 0 && (1..=spare.min(surplus(second))).contains(&here[second])
        };
        let vacated = self.places.iter().find(|(_, place)| is_closed && least[second] == 0 && is_vacated(place)).map(|(key, _)| key);
        let stays = |departure: &Departure<'_, Key, Id>| vacated != Some(departure.place);
        let departures = Version::BOTH.into_iter().flat_map(|version| self.departures(split, version).into_iter().sorted_by_key(stays).take(surplus(version)));
        let departures = departures.sorted().sorted_by_key(stays).take(spare).collect_vec();

        let is_stuck = may_replace && arrivals.is_empty() && departures.is_empty();
        let mut short = [first, second].into_iter().filter(|&version| is_stuck && missing[version] > 0);
        let replaced = short.find_map(|version| self.replaced(split, version, placed, Versions { candidate, stable: needed }));
        (arrivals, departures.into_iter().chain(replaced.into_iter().flatten()).collect())
    }

    pub fn outlook(&self, split: Split) -> (Versions<usize>, Versions<Option<Weight>>) {
        let places = self.places.iter().map(|(key, place)| {
            let members = Versions::from_fn(|version| Members::<()>::Count(place.members[version].own()));
            (key, Place { desired: place.desired, room: place.room, is_exclusive: place.is_exclusive, members })
        });
        let counted = Workload { desired: self.desired, surge: self.surge, only: self.only, places: places.collect() };
        let settled = iter::successors(Some(counted), |workload| workload.scaled(split)).last();
        let copies = settled.map_or_default(|workload| workload.serving());
        (copies, split.weights(self.desired, copies))
    }

    pub(crate) fn is_short(&self) -> bool { self.only != Some(Version::Stable) && self.capacity() < self.desired }

    const fn wanted(&self, split: Split) -> usize {
        match (split, self.only) {
            (Split::Stable, Some(Version::Candidate)) => 0,
            (Split::Stable, None | Some(Version::Stable)) | (Split::Both(_), _) => self.desired,
        }
    }

    fn capacity(&self) -> usize { self.places.values().map(Place::capacity).fold(0, usize::saturating_add) }

    fn extent(&self) -> usize { self.places.values().map(|place| place.capacity().max(place.serving().total())).fold(0, usize::saturating_add) }

    fn count(&self, copies: impl Fn(&Place<Id>) -> Versions<usize>) -> Versions<usize> { Versions::from_fn(|version| self.places.values().map(|place| copies(place)[version]).sum()) }

    fn bounds(&self, split: Split) -> Bounds {
        let wanted = self.wanted(split);
        let capacity = self.capacity().max(self.extent().min(wanted));
        let (desired, most) = (wanted.min(capacity), wanted.saturating_add(self.surge).min(capacity));
        let candidate = match (split, self.only) {
            (Split::Stable, _) | (Split::Both(_), Some(Version::Stable)) => 0,
            (Split::Both(weight), None) if weight < Weight::WHOLE => weight.of(desired).min(most.saturating_sub(1)),
            (Split::Both(_), None | Some(Version::Candidate)) => desired,
        };
        let stable = match self.only {
            Some(Version::Candidate) => 0,
            None | Some(Version::Stable) => desired.min(most - candidate),
        };
        let needed = (desired - candidate).min(stable);
        let least = match split {
            Split::Both(weight) if weight < Weight::WHOLE => stable,
            Split::Stable | Split::Both(_) => needed,
        };
        Bounds { candidate, stable: least..=stable, needed }
    }

    fn arrivals<'workload>(&'workload self, split: Split, version: Version, count: usize, taken: &[Arrival<'workload, Key, Id>]) -> Vec<Arrival<'workload, Key, Id>> {
        let openings = self.places.iter().flat_map(|(key, place)| {
            let (kept, capacity, serving) = (place.kept(split), place.capacity(), place.serving().total());
            let earlier = taken.iter().filter(|arrival| arrival.place == key).collect_vec();
            let is_named = &|id: &Id| earlier.iter().any(|arrival| matches!(arrival.action, Action::Resume(named) | Action::Stop(named) if named == id));
            let superseded = place.members[version].each([State::Draining]).filter(|member| member.is_superseded);
            let foreign = iter::chain(place.members[version.other()].each([State::Draining]), superseded).filter(|member| !is_named(&member.id)).collect_vec();
            let is_open = !place.is_exclusive || (earlier.is_empty() && serving == place.own()[version]);
            let is_vacant = !place.is_exclusive || foreign.is_empty();

            let draining = Version::BOTH.into_iter().map(|version| place.members[version].each([State::Draining]).count()).sum::<usize>();
            let starting = earlier.iter().filter(|arrival| arrival.opening == Opening::Free).count();
            let free = if is_vacant { capacity.saturating_sub(serving + draining + starting) } else { 0 };
            let resumed = |state| place.members[version].each([state]).filter(move |member| !member.is_superseded && !is_named(&member.id)).map(|member| Action::Resume(&member.id));
            let returning = resumed(State::Draining).filter(|_| is_vacant).map(|action| (Opening::Draining, action));
            let started = resumed(State::Stopped).chain(iter::repeat_with(|| Action::Start { place: key, version })).take(free).map(|action| (Opening::Free, action));
            let vacated = foreign.iter().map(|member| (Opening::Occupied, Action::Stop(&member.id)));

            let present = kept.total() + earlier.len();
            let left = if is_open { capacity.saturating_sub(present).min(count) } else { 0 };
            let openings = returning.chain(started).chain(vacated).take(left).enumerate();
            let turned = openings.map(|(index, (opening, action))| {
                let turn = (opening, (present + index).checked_signed_diff(place.desired), kept[version] + index, key);
                (turn, Arrival { place: key, opening, action })
            });
            turned.collect_vec()
        });
        openings.k_smallest_by_key(count, |(turn, _)| *turn).map(|(_, arrival)| arrival).collect()
    }

    fn departures(&self, split: Split, version: Version) -> Vec<Departure<'_, Key, Id>> { self.places.iter().flat_map(|(key, place)| place.departures(key, split, version)).sorted().collect() }

    fn replaced(&self, split: Split, short: Version, placed: Versions<usize>, needed: Versions<usize>) -> Option<Vec<Departure<'_, Key, Id>>> {
        let vacating = self.places.iter().flat_map(|(key, place)| {
            let departures = Version::BOTH.into_iter().flat_map(|version| place.departures(key, split, version));
            let foreign = departures.filter(|departure| departure.version != short || departure.standing == Standing::Superseded).sorted().collect_vec();
            match place.is_exclusive {
                true if place.kept(split)[short] < place.capacity() => vec![foreign],
                false if place.serving().total() <= place.capacity() => foreign.into_iter().map(|departure| vec![departure]).collect(),
                true | false => Vec::new(),
            }
        });
        let has_opening = !self.arrivals(split, short, 1, &[]).is_empty();
        let elsewhere = Version::BOTH.into_iter().flat_map(|version| self.departures(split, version));
        let elsewhere = elsewhere.filter(|departure| has_opening && (departure.version != short || departure.standing != Standing::Kept)).map(|departure| vec![departure]);
        let may_leave = |departures: &Vec<Departure<'_, Key, Id>>| {
            let kept = departures.iter().filter(|departure| departure.standing == Standing::Kept).count();
            !departures.is_empty() && (kept == 0 || placed[short.other()] >= needed[short.other()] + kept)
        };
        let crowded = || {
            let returning = self.places.iter().filter(|(_, place)| split == Split::Stable && !place.is_exclusive && place.kept(split)[short] < place.capacity());
            returning.flat_map(|(key, place)| place.departures(key, split, short.other())).min().map(|departure| vec![departure])
        };
        vacating.chain(elsewhere).filter(may_leave).min().or_else(crowded)
    }

    fn combined<'workload>(&'workload self, arrivals: Vec<Arrival<'workload, Key, Id>>, departures: Vec<Departure<'workload, Key, Id>>) -> Vec<Action<'workload, Key, Id>> {
        let counts = self.places.iter().cartesian_product(Version::BOTH).filter_map(|((key, place), version)| match place.members[version] {
            Members::Count(serving) => Some((key, version, serving)),
            Members::Each(_) => None,
        });
        let is_start = |arrival: &Arrival<'_, Key, Id>, key: &Key, version: Version| arrival.place == key && matches!(arrival.action, Action::Start { version: started, .. } if started == version);
        let scaled = counts.filter_map(|(key, version, serving)| {
            let started = arrivals.iter().filter(|&arrival| is_start(arrival, key, version)).count();
            let ended = departures.iter().filter(|departure| departure.place == key && departure.version == version).count();
            (started != ended).then(|| Action::Scale { place: key, version, copies: serving + started - ended })
        });
        let scaled = scaled.collect_vec();
        let is_counted =
            |action: &Action<'_, Key, Id>| matches!(action, Action::Start { place, version } if self.places.get(*place).is_some_and(|place| matches!(place.members[*version], Members::Count(_))));
        let entering = arrivals.into_iter().map(|arrival| arrival.action).filter(|action| !is_counted(action));
        entering.chain(departures.into_iter().filter_map(|departure| departure.id.map(Action::Drain))).chain(scaled).collect()
    }
}

impl<Key: Copy + Ord> Workload<Key, ()> {
    fn scaled(&self, split: Split) -> Option<Self> {
        let (arrivals, departures) = self.round(split, true);
        let actions = self.combined(arrivals, departures);
        let count = |key: Key, version: Version| {
            actions.iter().find_map(|action| match *action {
                Action::Scale { place, version: scaled, copies } if *place == key && scaled == version => Some(copies),
                Action::Resume(()) | Action::Start { .. } | Action::Drain(()) | Action::Stop(()) | Action::Scale { .. } => None,
            })
        };
        let places = self.places.iter().map(|(&key, place)| {
            let serving = place.serving();
            (key, Place { members: Versions::from_fn(|version| Members::Count(count(key, version).unwrap_or(serving[version]))), ..*place })
        });
        (!actions.is_empty()).then(|| Self { places: places.collect(), ..*self })
    }
}
