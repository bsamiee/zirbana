use core::cmp::Reverse;
use core::num::NonZero;
use core::ops::Index;
use core::{iter, ptr};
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
}

#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Deserialize, Serialize, schemars::JsonSchema)]
#[schemars(rename = "VersionCopies")]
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

#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Deserialize, Serialize, derive_more::Display, derive_more::Into, schemars::JsonSchema)]
#[schemars(with = "f64", description = "Part of the whole, above zero and up to one.", extend("exclusiveMinimum" = 0, "maximum" = 1))]
#[serde(try_from = "f64", into = "f64")]
#[display("{}%", f64::from(_0.get()) / 1e4)]
pub struct Weight(NonZero<u32>);

impl Weight {
    pub const WHOLE: Self = Self(const { NonZero::new(1_000_000).unwrap() });

    pub const fn of(self, copies: usize) -> usize { copies.saturating_mul(self.0.get() as usize).div_ceil(Self::WHOLE.0.get() as usize) }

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

#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Deserialize, Serialize, schemars::JsonSchema)]
#[schemars(description = "Versions of a program that run, and the part the new one gets while both do.")]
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

    pub fn share<'fleet, Key: Ord + 'fleet, Id: Ord + 'fleet>(self, fleet: impl IntoIterator<Item = &'fleet Workload<Key, Id>>) -> Option<Weight> {
        fleet.into_iter().filter_map(|workload| workload.outlook(self).weights.candidate).min()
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

#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord)]
pub enum State {
    Serving,
    Ready,
    Draining,
    Stopped,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Standing {
    Current,
    Outdated,
    Superseded,
}

#[expect(unevaluated_default_field_value, reason = "No default names the type parameter, so every instance evaluates it alike")]
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Member<Id> {
    pub id: Id,
    pub state: State = State::Serving,
    pub standing: Standing = Standing::Current,
    pub is_busy: bool = false,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Place<Id> {
    pub desired: usize,
    pub room: Option<usize>,
    pub is_exclusive: bool,
    pub members: Versions<Vec<Member<Id>>>,
}

impl<Id> Place<Id> {
    pub fn capacity(&self) -> Option<usize> { self.room.map(|room| self.desired.saturating_add(room)) }
}

// --- [ACTIONS]

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum Action<'workload, Key, Id> {
    Resume(&'workload Id),
    Start { place: &'workload Key, version: Version },
    Drain(&'workload Id),
    Stop(&'workload Id),
}

// --- [SLOTS]

#[derive(Clone, Copy)]
struct PlacedCopy<Id> {
    version: Version,
    is_current: bool,
    is_busy: bool,
    state: State,
    id: Id,
}

impl<Id> PlacedCopy<Id> {
    fn is_of(&self, version: Version) -> bool { self.is_current && self.version == version }

    const fn serves(&self) -> bool { matches!(self.state, State::Serving | State::Ready) }
}

#[derive(Clone, Copy, PartialEq, Eq, PartialOrd, Ord)]
enum Occupancy {
    Held { is_idle: bool },
    Returning,
    Free,
    Ending,
    Occupied { copies: usize, is_current: bool, is_busy: bool },
    Misplaced,
}

struct Slot<'workload, Key, Id> {
    turn: (Occupancy, Option<isize>, &'workload Key),
    version: Version,
    copy: Option<PlacedCopy<&'workload Id>>,
    leaving: Vec<PlacedCopy<&'workload Id>>,
}

impl<'workload, Key, Id> Slot<'workload, Key, Id> {
    const fn is_held(&self) -> bool { matches!(self.turn.0, Occupancy::Held { .. } | Occupancy::Misplaced) }

    const fn is_occupied(&self) -> bool { matches!(self.turn.0, Occupancy::Occupied { .. }) }

    fn actions(self) -> Vec<Action<'workload, Key, Id>> {
        let Self { turn: (occupancy, _, place), version, copy, leaving } = self;
        match occupancy {
            Occupancy::Returning | Occupancy::Free => vec![copy.map_or(Action::Start { place, version }, |copy| Action::Resume(copy.id))],
            Occupancy::Ending => leaving.into_iter().map(|copy| Action::Stop(copy.id)).collect(),
            Occupancy::Held { .. } | Occupancy::Occupied { .. } | Occupancy::Misplaced => Vec::new(),
        }
    }
}

struct Site<'workload, Key, Id> {
    key: &'workload Key,
    place: &'workload Place<Id>,
    taken: usize,
    copies: Vec<PlacedCopy<&'workload Id>>,
}

impl<'workload, Key: Ord, Id> Site<'workload, Key, Id> {
    fn new((key, place): (&'workload Key, &'workload Place<Id>), is_renewing: bool) -> Self {
        let is_current = |standing: Standing| match standing {
            Standing::Current => true,
            Standing::Outdated => !is_renewing || place.is_exclusive,
            Standing::Superseded => false,
        };
        let copies = Version::BOTH.into_iter().flat_map(|version| {
            place.members[version].iter().map(move |member| {
                let Member { id, state, standing, is_busy } = member;
                PlacedCopy { version, is_current: is_current(*standing), is_busy: *is_busy, state: *state, id }
            })
        });
        Self { key, place, taken: 0, copies: copies.sorted_by_key(|copy| (Reverse(copy.state.max(State::Ready)), copy.is_current, copy.is_busy)).collect() }
    }

    fn capacity(&self) -> usize { self.place.capacity().unwrap_or(usize::MAX) }

    fn room(&self, taken: usize) -> usize { if self.place.is_exclusive && taken > 0 { 0 } else { self.capacity().saturating_sub(taken) } }

    fn slots(&self, version: Version, most: usize) -> impl Iterator<Item = Slot<'workload, Key, Id>> + use<'workload, Key, Id> {
        let (key, desired, taken, room) = (self.key, self.place.desired, self.taken, self.room(self.taken));
        let (others, own): (Vec<_>, Vec<_>) = self.copies.iter().copied().partition(|copy| !copy.is_of(version));
        let others = others.into_iter().filter(|copy| copy.state < State::Stopped).collect_vec();
        let own = own.into_iter().rev().collect_vec();
        let [serving, present] = [State::Ready, State::Draining].map(|last| own.iter().filter(|copy| copy.state <= last).count());
        let (undisturbed, shared) = if self.place.is_exclusive { (serving, 0) } else { (present, self.capacity()) };
        (0..room.max(serving).min(most)).map(move |index| {
            let gone = |slots: usize| if slots > undisturbed { (taken + slots + others.len()).saturating_sub(shared).min(others.len()) } else { 0 };
            let (left, _) = others.split_at(gone(index + 1));
            let (_, leaving) = left.split_at(gone(index));
            let copy = own.get(index).copied();
            let occupancy = match (left.last(), copy) {
                (_, Some(copy)) if copy.serves() =>
                    if index < room {
                        Occupancy::Held { is_idle: !copy.is_busy }
                    } else {
                        Occupancy::Misplaced
                    },
                (Some(last), _) if last.serves() => Occupancy::Occupied { copies: leaving.iter().filter(|copy| copy.serves()).count(), is_current: last.is_current, is_busy: last.is_busy },
                (Some(_), _) => Occupancy::Ending,
                (None, Some(copy)) if copy.state == State::Draining => Occupancy::Returning,
                (None, _) => Occupancy::Free,
            };
            Slot { turn: (occupancy, (taken + index).checked_signed_diff(desired), key), version, copy, leaving: leaving.to_vec() }
        })
    }

    fn best(sites: &[Self], version: Version, most: usize, is_closed: bool) -> impl Iterator<Item = Slot<'workload, Key, Id>> + use<'workload, Key, Id> {
        let slots = sites.iter().map(|site| site.slots(version, most).filter(move |slot| !(is_closed && slot.is_occupied())));
        slots.kmerge_by(|slot, other| slot.turn < other.turn)
    }

    fn after(self, slots: &[Slot<'workload, Key, Id>]) -> Self {
        let own = slots.iter().filter(|slot| slot.turn.2 == self.key).collect_vec();
        let is_gone = |copy: &PlacedCopy<&Id>| own.iter().flat_map(|slot| slot.leaving.iter().chain(&slot.copy)).any(|other| ptr::eq(other.id, copy.id));
        Self { taken: self.taken + own.len(), copies: self.copies.into_iter().filter(|copy| !is_gone(copy)).collect(), ..self }
    }
}

// --- [WORKLOADS]

struct Goal {
    lead: Version,
    wanted: usize,
    count: usize,
    beside: usize,
    is_shared: bool,
}

struct Plan<'workload, Key, Id> {
    wanted: usize,
    arrivals: Vec<Slot<'workload, Key, Id>>,
    departures: Vec<PlacedCopy<&'workload Id>>,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Outlook {
    pub copies: Versions<usize>,
    pub weights: Versions<Option<Weight>>,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Workload<Key, Id> {
    pub desired: usize,
    pub surge: usize,
    pub only: Option<Version>,
    pub places: BTreeMap<Key, Place<Id>>,
}

impl<Key: Ord, Id: Ord> Workload<Key, Id> {
    pub fn capacity(&self) -> Option<usize> { self.places.values().map(Place::capacity).sum() }

    fn has_room(&self) -> bool { self.capacity().is_none_or(|capacity| capacity >= self.desired) }

    pub(crate) fn is_short(&self) -> bool { self.only != Some(Version::Stable) && !self.has_room() }

    pub fn serving(&self) -> Versions<usize> { self.count(State::Ready) }

    fn count(&self, last: State) -> Versions<usize> { Versions::from_fn(|version| self.places.values().flat_map(|place| &place.members[version]).filter(|member| member.state <= last).count()) }

    pub fn weights(&self, split: Split) -> Versions<Option<Weight>> { split.weights(self.desired, self.count(State::Serving)) }

    pub fn is_reached(&self, split: Split) -> bool {
        let Plan { arrivals, departures, .. } = self.plan(split);
        arrivals.is_empty() && departures.is_empty()
    }

    pub fn outlook(&self, split: Split) -> Outlook {
        let (serving, Plan { arrivals, departures, .. }) = (self.serving(), self.plan(split));
        let copies = Versions::from_fn(|version| {
            let arriving = arrivals.iter().filter(|slot| slot.version == version).count();
            serving[version] + arriving - departures.iter().filter(|copy| copy.version == version).count()
        });
        Outlook { copies, weights: split.weights(self.desired, copies) }
    }

    pub fn actions(&self, split: Split) -> Vec<Action<'_, Key, Id>> {
        let Plan { wanted, arrivals, departures } = self.plan(split);
        let (serving, visited) = (self.serving().total(), self.count(State::Serving).total());
        let open = arrivals.into_iter().filter(|slot| !slot.is_occupied());
        let entering = open.take(wanted.saturating_add(self.surge).saturating_sub(serving)).flat_map(Slot::actions).collect_vec();
        let leaving = serving.saturating_sub(wanted).max(entering.is_empty().into());
        let is_return = split == Split::Stable && self.only != Some(Version::Stable);
        let replaceable = if visited == serving || is_return { serving } else { visited.saturating_sub(self.desired) };
        let (visited, others): (Vec<_>, Vec<_>) = departures.into_iter().take(leaving).partition(|copy| copy.state == State::Serving);
        entering.into_iter().chain(others.into_iter().chain(visited.into_iter().take(replaceable)).map(|copy| Action::Drain(copy.id))).collect()
    }

    // --- [PLANS]

    fn goal(&self, split: Split) -> Goal {
        let most = self.desired.saturating_add(self.surge);
        let room = self.capacity().map_or(most, |capacity| capacity.min(most));
        let alone = |lead: Version, wanted: usize| Goal { lead, wanted, count: wanted, beside: 0, is_shared: false };
        match (split, self.only) {
            (Split::Stable, Some(Version::Candidate)) => alone(Version::Stable, 0),
            (Split::Stable, None | Some(Version::Stable)) => alone(Version::Stable, self.desired),
            (Split::Both(_), Some(only)) => alone(only, self.desired),
            (Split::Both(weight), None) => {
                let is_shared = weight < Weight::WHOLE;
                let count = if is_shared { weight.of(self.desired).min(room.saturating_sub(1)) } else { self.desired };
                Goal { lead: Version::Candidate, wanted: self.desired, count, beside: self.desired.min(room.saturating_sub(count)), is_shared }
            }
        }
    }

    fn plan(&self, split: Split) -> Plan<'_, Key, Id> {
        let Goal { lead, wanted, count, beside, is_shared } = self.goal(split);
        let is_closed = split != Split::Stable && !self.has_room();
        let is_renewing = self.surge > 0 && self.places.values().any(|place| place.room != Some(0));
        let sites = self.places.iter().map(|place| Site::new(place, is_renewing)).collect_vec();

        let misplaced = |site: &Site<'_, Key, Id>| site.copies.iter().filter(|copy| copy.serves() && copy.is_of(Version::Stable)).count().saturating_sub(site.capacity());
        let needed = wanted.saturating_sub(count).max(is_shared.into()).min(beside).saturating_sub(sites.iter().map(misplaced).sum());
        let room = |slots: &[Slot<'_, Key, Id>]| {
            let taken = |site: &Site<'_, Key, Id>| slots.iter().filter(|slot| slot.turn.2 == site.key).count();
            sites.iter().map(|site| site.room(taken(site))).fold(0, usize::saturating_add)
        };
        let led = Site::best(&sites, lead, count, is_closed).fold(Vec::new(), |mut led, slot| {
            if led.len() < count {
                let least = if slot.is_held() { 0 } else { needed.min(room(&led)) };
                led.push(slot);
                let is_refused = room(&led) < least;
                led.pop_if(|_| is_refused);
            }
            led
        });
        let sites = sites.into_iter().map(|site| site.after(&led)).collect_vec();

        let beside = beside.max(wanted.saturating_sub(led.len()));
        let following = Site::best(&sites, Version::Stable, beside, is_closed).take_while(|slot| is_shared || matches!(slot.turn.0, Occupancy::Held { .. })).take(beside).collect_vec();
        let sites = sites.into_iter().map(|site| site.after(&following)).collect_vec();

        let unfilled = wanted.saturating_sub(led.len() + following.len());
        let arrivals = led.into_iter().chain(following).filter(|slot| !slot.is_held()).collect_vec();
        let evicted = arrivals.iter().flat_map(|slot| &slot.leaving).copied().filter(PlacedCopy::serves).collect_vec();
        let others = sites.iter().flat_map(|site| {
            let serving = site.copies.iter().rev().filter(|copy| copy.serves());
            iter::zip(site.taken.., serving).map(move |(number, copy)| {
                let excess = Reverse(number.checked_signed_diff(site.place.desired));
                ((copy.is_current, number < site.capacity(), copy.is_busy, excess, site.key), *copy)
            })
        });
        let others = others.sorted_by_key(|(turn, _)| *turn).map(|(_, copy)| copy).collect_vec();
        let leaving = others.len().saturating_sub(unfilled);
        Plan { wanted, arrivals, departures: evicted.into_iter().chain(others.into_iter().take(leaving)).collect() }
    }
}
