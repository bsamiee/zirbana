use core::borrow::Borrow;
use core::net::IpAddr;
use core::num::NonZero;
use std::collections::{BTreeMap, BTreeSet};

use itertools::Itertools;
use jiff::Timestamp;
use schemars::JsonSchema;
use serde::{Deserialize, Serialize};
use uuid::Uuid;
use zirbana::quantities::Duration;
use zirbana::reference::{Address, ComputeTarget, Id, Kind, ProcessReference, Segment};
use zirbana_placement::resources::Run;
use zirbana_provisioning::record::Request;
use zirbana_reachability::paths::Path;
use zirbana_rollouts::autoscaling::{Cause, Desired};

use super::Snapshot;
use super::release::{Contents, ReleaseVersion, release_id};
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
    pub(crate) fn targets(&self) -> impl Iterator<Item = &ComputeTarget> { self.places.keys().chain(self.members.values().map(|member| &member.on)) }

    pub fn stands_on(&self, target: &ComputeTarget) -> bool { self.targets().any(|on| on == target) }

    pub fn present(&self) -> impl Iterator<Item = &Member> { self.members.values().filter(|member| member.service != Service::Stopped) }

    pub fn serving(&self) -> impl Iterator<Item = (&String, &Member)> { self.members.iter().filter(|(_, member)| member.service == Service::Serving) }

    pub fn is_former(&self, member: &Member, next: Option<Uuid>) -> bool { !self.places.contains_key(&member.on) || next.is_some_and(|next| !member.fits.contains(&next)) }

    pub(crate) fn numbers(&self, target: &ComputeTarget) -> impl Iterator<Item = NonZero<usize>> {
        let lasting = self.members.values().filter(move |member| member.on == *target && matches!(member.service, Service::Starting { .. } | Service::Serving));
        lasting.filter_map(|member| member.copies.number).sorted()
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
            copies: copies.scaled(copies.wanted, until),
            drain: run.keep.drains_within(),
            ports,
            service: Service::Starting { until },
            ..
        }
    }

    pub(crate) fn container<'member>(&'member self, name: &'member str) -> &'member str { self.id.as_deref().unwrap_or(name) }

    pub(crate) fn serving(&self) -> usize { if self.service == Service::Serving { self.copies.serving() } else { 0 } }

    pub(crate) fn fitting(&self, version: Option<ReleaseVersion<'_>>) -> Option<Uuid> { version.map(|version| version.release).filter(|release| self.fits.contains(release)) }

    pub(crate) const fn awaited_until(&self) -> Option<Timestamp> {
        match self.service {
            Service::Starting { until } => Some(until),
            Service::Serving => self.copies.until,
            Service::Leaving { .. } | Service::Stopped => None,
        }
    }

    pub(crate) fn is_outdated(&self, state: &Snapshot) -> bool {
        let is_moved = |(volume, source): (&Id<{ Kind::Volume }>, &VolumeSource)| state.volumes.declared(volume).is_some_and(|recorded| recorded.source() != *source);
        self.volumes.iter().any(is_moved)
    }

    pub(crate) fn may_retry(&self) -> bool { self.retry.is_none_or(|retry| retry.after <= Timestamp::now()) }

    pub(crate) fn drained_by(&self, now: Timestamp) -> Timestamp { self.copies.number.map_or(now, |_| after(now, self.drain)) }
}

#[stored(Copy, schemars::JsonSchema)]
pub struct Copies {
    pub number: Option<NonZero<usize>> = None,
    pub wanted: usize,
    pub ready: usize,
    #[schemars(with = "Option<String>")]
    pub until: Option<Timestamp> = None,
}

impl Copies {
    pub(crate) const PROGRESS_DEADLINE: core::time::Duration = core::time::Duration::from_mins(10);

    pub(crate) fn deadline(self, startup: Duration) -> Timestamp {
        let placement = self.number.map_or(Self::PROGRESS_DEADLINE, |_| core::time::Duration::ZERO);
        after(Timestamp::now(), startup).checked_add(placement).unwrap_or(Timestamp::MAX)
    }

    pub fn count(self) -> usize { self.wanted.max(self.ready) }

    pub fn serving(self) -> usize { self.wanted.min(self.ready) }

    pub(crate) const fn reached(self) -> Self { Self { ready: self.wanted, until: None, ..self } }

    pub(crate) const fn kept(self) -> Self { Self { wanted: self.ready, until: None, ..self } }

    pub(crate) fn scaled(self, wanted: usize, until: Timestamp) -> Self { Self { wanted, until: (wanted > self.ready).then_some(until), ..self } }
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
    pub(crate) fn replicas_of(&self, program: impl Borrow<Address>) -> &Replicas {
        self.replicas.get::<Address>(program.borrow()).unwrap_or(const { &Replicas { desired: Desired { copies: 0, since: Timestamp::UNIX_EPOCH, cause: Cause::Declared }, .. } })
    }

    pub(crate) fn processes(&self) -> impl Iterator<Item = (ProcessReference, &Replicas)> {
        self.replicas.iter().filter_map(|(process, replicas)| Some((ProcessReference::try_from(process).ok()?, replicas)))
    }

    pub(crate) fn copies(&self) -> impl Iterator<Item = (&Address, &String, &Member)> {
        self.replicas.iter().flat_map(|(process, replicas)| replicas.members.iter().map(move |(name, member)| (process, name, member)))
    }

    pub(crate) fn left_copies(&self, includes: impl Fn(&Address, &Replicas, &Member) -> bool) -> impl Iterator<Item = String> {
        self.replicas.iter().filter_map(move |(process, replicas)| {
            let mut left = replicas.present().filter(|member| includes(process, replicas, member) && self.target(&member.on).retains_work());
            left.next().map(|Member { on, service, .. }| match service {
                Service::Leaving { until } => format!("a copy of {process} on {on} finishes its open connections or jobs, with time until {until}"),
                Service::Starting { .. } | Service::Serving | Service::Stopped => format!("a copy of {process} still serves on {on}"),
            })
        })
    }

    pub(crate) fn left_on(&self, on: &ComputeTarget) -> impl Iterator<Item = String> {
        let is_leaving = |member: &Member, replicas: &Replicas| matches!(member.service, Service::Leaving { .. }) || replicas.is_former(member, None);
        self.left_copies(move |_, replicas, member| member.on == *on && is_leaving(member, replicas) && !self.target(on).is_returning())
    }

    pub(crate) fn copies_of(&self, request: &Request<Infrastructure>) -> BTreeMap<ComputeTarget, usize> {
        let (release, app) = (release_id(request), request.work_of::<Contents>().map(|contents| Address::from(&contents.app.id)));
        let own = self.replicas.iter().filter(|(owner, _)| app.as_ref().is_some_and(|app| app.contains(owner))).flat_map(|(_, replicas)| replicas.present());
        own.filter(|member| member.fits.contains(&release)).map(|member| (member.on.clone(), member.copies.count())).into_grouping_map().sum().into_iter().collect()
    }

    pub(crate) fn forget_replicas(&mut self, is_written: impl Fn(&Address) -> bool) {
        let Self { records, replicas, .. } = self;
        let is_released = |process: &Address| records.get(&process.owner().child(Segment::Release)).is_some_and(|release| !release.is_vacant());
        replicas.retain(|process, _| !is_written(&process.operation()) || is_released(process));
    }
}
