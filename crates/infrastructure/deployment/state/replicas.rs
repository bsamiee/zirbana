use core::net::IpAddr;
use core::num::NonZero;
use std::collections::{BTreeMap, BTreeSet};

use itertools::Itertools;
use jiff::Timestamp;
use schemars::JsonSchema;
use serde::{Deserialize, Serialize};
use uuid::Uuid;
use zirbana::quantities::Duration;
use zirbana::reference::{Address, ComputeTarget, Id, Kind, ProcessReference};
use zirbana_placement::resources::Run;
use zirbana_provisioning::record::Request;
use zirbana_reachability::paths::Path;
use zirbana_rollouts::autoscaling::Desired;

use super::Snapshot;
use super::release::{Contents, ReleaseVersion};
use super::volumes::VolumeSource;
use super::work::workloads::Generation;
use super::work::{Infrastructure, Rewrite, stored};

// --- [TYPES] ---------------------------------------------------------------------------

#[stored(schemars::JsonSchema)]
pub struct Replicas {
    pub desired: Desired,
    pub places: BTreeMap<ComputeTarget, usize> = BTreeMap::new(),
    pub members: BTreeMap<String, Member> = BTreeMap::new(),
    pub drained: BTreeSet<Uuid> = BTreeSet::new(),
}

impl Replicas {
    pub fn stands_on(&self, target: &ComputeTarget) -> bool { self.places.contains_key(target) || self.members.values().any(|member| member.on == *target) }

    pub fn present(&self) -> impl Iterator<Item = &Member> { self.members.values().filter(|member| member.service != Service::Stopped) }

    pub fn serving(&self) -> impl Iterator<Item = (&String, &Member)> { self.members.iter().filter(|(_, member)| member.service == Service::Serving) }

    pub fn left(&self) -> impl Iterator<Item = &Member> { self.present().filter(|member| !self.places.contains_key(&member.on)) }

    pub fn is_former(&self, member: &Member, next: Option<Uuid>) -> bool { !self.places.contains_key(&member.on) || next.is_some_and(|next| !member.fits.contains(&next)) }

    pub(crate) fn numbers(&self, target: &ComputeTarget) -> impl Iterator<Item = NonZero<usize>> {
        let lasting = self.members.values().filter(move |member| member.on == *target && matches!(member.service, Service::Starting { .. } | Service::Serving));
        lasting.filter_map(|member| member.copies.number()).sorted()
    }
}

#[stored]
pub struct Placed {
    pub desired: Desired,
    pub places: BTreeMap<ComputeTarget, usize> = BTreeMap::new(),
}

#[stored(schemars::JsonSchema)]
pub struct Member {
    pub release: Uuid,
    pub settings: Uuid,
    pub fits: BTreeSet<Uuid> = BTreeSet::new(),
    pub on: ComputeTarget,
    #[schemars(with = "String")]
    pub since: Timestamp,
    pub copies: Copies,
    pub drain: Duration,
    pub id: Option<String> = None,
    pub ports: BTreeMap<NonZero<u16>, NonZero<u16>> = BTreeMap::new(),
    #[schemars(skip)]
    pub paths: BTreeMap<Address, Path<Address>> = BTreeMap::new(),
    #[schemars(skip)]
    pub credentials: BTreeSet<Generation> = BTreeSet::new(),
    pub volumes: BTreeMap<Id<{ Kind::Volume }>, VolumeSource> = BTreeMap::new(),
    pub addresses: Option<BTreeSet<IpAddr>> = None,
    pub retry: Option<Retry> = None,
    pub service: Service,
}

#[stored(Copy, schemars::JsonSchema)]
pub struct Retry {
    pub tries: u32,
    #[schemars(with = "String")]
    pub after: Timestamp,
}

impl Retry {
    const SHORTEST: core::time::Duration = core::time::Duration::from_secs(30);
    const LONGEST: core::time::Duration = core::time::Duration::from_hours(1);

    pub(crate) fn next(earlier: Option<Self>, now: Timestamp) -> Self {
        let tries = earlier.map_or(0, |earlier| earlier.tries);
        let pause = Self::SHORTEST.saturating_mul(2_u32.saturating_pow(tries)).min(Self::LONGEST);
        Self { tries: tries.saturating_add(1), after: now.checked_add(pause).unwrap_or(Timestamp::MAX) }
    }
}

impl Member {
    pub(crate) fn starting(run: &Run<()>, release: Uuid, on: ComputeTarget, copies: Copies, ports: BTreeMap<NonZero<u16>, NonZero<u16>>) -> Self {
        let until = copies.deadline(run.keep.starts_within());
        Self {
            release,
            settings: release,
            fits: BTreeSet::from([release]),
            on,
            since: Timestamp::now(),
            copies: copies.scaled(copies.wanted(), until),
            drain: run.keep.drains_within(),
            ports,
            service: Service::Starting { until },
            ..
        }
    }

    pub(crate) fn container<'member>(&'member self, name: &'member str) -> &'member str { self.id.as_deref().unwrap_or(name) }

    pub(crate) fn fitting(&self, version: Option<ReleaseVersion<'_>>) -> Option<Uuid> { version.map(|version| version.release).filter(|release| self.fits.contains(release)) }

    pub(crate) const fn awaited_until(&self) -> Option<Timestamp> {
        match (self.service, self.copies) {
            (Service::Starting { until }, _) => Some(until),
            (Service::Serving, Copies::Counted { until, .. }) => until,
            (Service::Serving, Copies::Numbered(_)) | (Service::Leaving { .. } | Service::Stopped, _) => None,
        }
    }

    pub(crate) fn is_outdated(&self, state: &Snapshot) -> bool {
        let is_moved = |(volume, source): (&Id<{ Kind::Volume }>, &VolumeSource)| state.volumes.named.get(volume).is_some_and(|recorded| recorded.source() != *source);
        self.volumes.iter().any(is_moved)
    }

    pub(crate) fn may_retry(&self) -> bool { self.retry.is_none_or(|retry| retry.after <= Timestamp::now()) }

    pub(crate) fn drained_by(&self, now: Timestamp) -> Timestamp {
        match self.copies {
            Copies::Numbered(_) => after(now, self.drain),
            Copies::Counted { .. } => now,
        }
    }
}

#[stored(Copy, schemars::JsonSchema)]
pub enum Copies {
    Numbered(NonZero<usize>),
    Counted {
        wanted: usize,
        ready: usize,
        #[schemars(with = "Option<String>")]
        until: Option<Timestamp>,
    },
}

impl Copies {
    pub(crate) const PROGRESS_DEADLINE: core::time::Duration = core::time::Duration::from_mins(10);

    pub(crate) fn deadline(self, startup: Duration) -> Timestamp {
        let placement = match self {
            Self::Numbered(_) => core::time::Duration::ZERO,
            Self::Counted { .. } => Self::PROGRESS_DEADLINE,
        };
        after(Timestamp::now(), startup).checked_add(placement).unwrap_or(Timestamp::MAX)
    }

    pub fn count(self) -> usize {
        match self {
            Self::Numbered(_) => 1,
            Self::Counted { wanted, ready, .. } => wanted.max(ready),
        }
    }

    pub const fn wanted(self) -> usize {
        match self {
            Self::Numbered(_) => 1,
            Self::Counted { wanted, .. } => wanted,
        }
    }

    pub fn ready(self) -> usize {
        match self {
            Self::Numbered(_) => 1,
            Self::Counted { wanted, ready, .. } => wanted.min(ready),
        }
    }

    pub const fn is_settled(self) -> bool {
        match self {
            Self::Numbered(_) => true,
            Self::Counted { wanted, ready, .. } => wanted == ready,
        }
    }

    pub(crate) const fn reached(self) -> Self {
        match self {
            Self::Numbered(_) => self,
            Self::Counted { wanted, .. } => Self::Counted { wanted, ready: wanted, until: None },
        }
    }

    pub(crate) const fn kept(self) -> Self {
        match self {
            Self::Numbered(_) => self,
            Self::Counted { ready, .. } => Self::Counted { wanted: ready, ready, until: None },
        }
    }

    pub(crate) fn scaled(self, wanted: usize, until: Timestamp) -> Self {
        match self {
            Self::Numbered(_) => self,
            Self::Counted { ready, .. } => Self::Counted { wanted, ready, until: (wanted > ready).then_some(until) },
        }
    }

    pub const fn number(self) -> Option<NonZero<usize>> {
        match self {
            Self::Numbered(number) => Some(number),
            Self::Counted { .. } => None,
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, JsonSchema, Rewrite)]
#[serde(tag = "state", rename_all = "camelCase")]
pub enum Service {
    Starting {
        #[schemars(with = "String")]
        until: Timestamp,
    },
    Serving,
    Leaving {
        #[schemars(with = "String")]
        until: Timestamp,
    },
    Stopped,
}

// --- [OPERATIONS] ----------------------------------------------------------------------

zirbana::Rewrite! { Infrastructure: Desired }

pub(crate) fn after(now: Timestamp, time: impl Into<Option<Duration>>) -> Timestamp { now.checked_add(time.into().map_or_default(core::time::Duration::from)).unwrap_or(Timestamp::MAX) }

impl Snapshot {
    pub(crate) fn lacks_copy(&self, process: &ProcessReference, on: &ComputeTarget, is_same: impl Fn(&str, &Member) -> bool) -> bool {
        let members = self.replicas.get(&Address::from(process)).into_iter().flat_map(|replicas| &replicas.members);
        !members.filter(|(_, member)| member.on == *on).any(|(name, member)| is_same(name, member))
    }

    pub(crate) fn copies(&self) -> impl Iterator<Item = (&Address, &ComputeTarget, Option<NonZero<usize>>)> {
        self.replicas.iter().flat_map(|(owner, replicas)| replicas.members.values().map(move |member| (owner, &member.on, member.copies.number())))
    }

    pub(crate) fn copies_of(&self, request: &Request<Infrastructure>) -> BTreeMap<ComputeTarget, usize> {
        let (release, app) = (request.release.unwrap_or(request.id), request.work_of::<Contents>().map(|contents| Address::from(&contents.app.id)));
        let own = self.replicas.iter().filter(|(owner, _)| app.as_ref().is_some_and(|app| app.contains(owner))).flat_map(|(_, replicas)| replicas.present());
        own.filter(|member| member.fits.contains(&release)).map(|member| (member.on.clone(), member.copies.count())).into_grouping_map().sum().into_iter().collect()
    }

    pub(crate) fn forget_replicas(&mut self, is_written: impl Fn(&Address) -> bool) {
        let Self { records, replicas, .. } = self;
        let runs = |workload: &Address| records.iter().any(|(address, record)| workload.contains(address) && !record.is_vacant());
        replicas.retain(|workload, _| !is_written(&workload.operation()) || runs(workload));
    }
}
