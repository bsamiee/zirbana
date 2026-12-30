use std::collections::BTreeSet;

use itertools::{Itertools, chain};
use jiff::Timestamp;
use nonempty_collections::NEBTreeSet;
use oci_spec::distribution::Reference;
use oci_spec::image::Digest;
use schemars::JsonSchema;
use serde::Serialize;
use uuid::Uuid;
use zirbana::errors::grouped;
use zirbana::names::Name;
use zirbana::reference::{Address, ComputeTarget, Segment};
use zirbana::resource::{self, queue::Role};
use zirbana_jobs::WorkerOrigin;
use zirbana_jobs::postgres::OpenWork;
use zirbana_provisioning::graph::Action;
use zirbana_provisioning::record::Request;

use super::release::{Contents, ReleaseVersion};
use super::replicas::{Member, Service};
use super::work::continuity::Restoration;
use super::work::workloads::Container;
use super::work::{Infrastructure, Resource, Work};
use super::{Committed, Snapshot};

// --- [TYPES] ---------------------------------------------------------------------------

// --- [JOBS]

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum OpenJobs {
    Unread,
    Read(Vec<OpenWork>),
}

impl<E> FromIterator<Result<Vec<OpenWork>, E>> for OpenJobs {
    fn from_iter<T: IntoIterator<Item = Result<Vec<OpenWork>, E>>>(databases: T) -> Self { databases.into_iter().flatten_ok().collect::<Result<_, _>>().map_or(Self::Unread, Self::Read) }
}

// --- [CONSUMERS]

#[derive(Debug, Clone, PartialEq, Eq, PartialOrd, Ord, Serialize, JsonSchema, derive_more::Display)]
#[serde(tag = "kind", rename_all = "camelCase", rename_all_fields = "camelCase")]
pub enum Consumer {
    #[display("it is the current release")]
    Current,
    #[display("its rollout is unfinished")]
    Rollout,
    #[display("copies of it serve")]
    Serving,
    #[display("copies of it drain until {until}")]
    Draining {
        #[schemars(with = "String")]
        until: Timestamp,
    },
    #[display("a restore starts its programs again")]
    Recovery,
    #[display("jobs of queue {queue} can only finish on its workers")]
    Jobs { queue: String },
    #[display("nobody could read whether jobs still need its workers")]
    UnreadJobs,
    #[display("a rollback returns to it")]
    Rollback,
    #[display("saved plan {id} returns to it")]
    Plan { id: Uuid },
    #[display("it starts once another backend grants what it imports")]
    Import,
}

impl Consumer {
    #[must_use]
    pub const fn runs(&self) -> bool {
        match self {
            Self::Current | Self::Rollout | Self::Serving | Self::Draining { .. } | Self::Recovery | Self::Jobs { .. } | Self::UnreadJobs => true,
            Self::Rollback | Self::Plan { .. } | Self::Import => false,
        }
    }

    const fn of(service: Service) -> Option<Self> {
        match service {
            Service::Starting { .. } | Service::Serving => Some(Self::Serving),
            Service::Leaving { until } => Some(Self::Draining { until }),
            Service::Stopped => None,
        }
    }
}

// --- [RELEASES]

#[derive(Debug)]
pub struct Retained<'state> {
    pub owner: Address,
    pub request: &'state Request<Infrastructure>,
    pub consumers: NEBTreeSet<Consumer>,
    members: Vec<(&'state str, &'state Member)>,
}

impl<'state> Retained<'state> {
    #[must_use]
    pub fn runs(&self) -> bool { self.consumers.iter().any(Consumer::runs) }

    #[must_use]
    pub fn contents(&self) -> Option<&'state Contents> { Contents::work(&self.request.work) }

    #[must_use]
    pub fn schema(&self, database: &Address) -> Option<&'state str> { self.contents()?.schema(database) }

    pub fn images(&self) -> impl Iterator<Item = (&'state ComputeTarget, &'state Digest)> + use<'state> { images(self.request) }

    pub fn references(&self) -> impl Iterator<Item = Reference> + use<'state> {
        let container = Container::work(&self.request.work).and_then(|container| container.image.as_ref()).map(|image| image.reference.clone());
        container.into_iter().chain(ReleaseVersion::read(self.request).into_iter().flat_map(|version| version.contents.registry_images(version.images.values())))
    }

    pub(crate) fn containers(&self, machine: &Name) -> impl Iterator<Item = &'state str> {
        self.members.iter().filter(move |(_, member)| member.on.try_as_machine_ref().is_some_and(|on| on.name() == machine)).flat_map(|&(name, member)| [name, member.container(name)])
    }
}

// --- [OPERATIONS] ----------------------------------------------------------------------

impl Snapshot {
    #[must_use]
    pub fn retained(&self, jobs: &OpenJobs) -> Vec<Retained<'_>> {
        let programs = self.programs().collect::<Vec<_>>();
        let version = |owner: &Segment, release: Uuid| programs.iter().find(|(root, request)| *root == owner && request.release.unwrap_or(request.id) == release).map(|(_, request)| request.id);
        let recorded = self.records.values().flat_map(|record| [(record.current.as_ref(), Consumer::Current), (record.open().filter(|request| request.action != Action::Remove), Consumer::Rollout)]);
        let recorded = recorded.filter_map(|(request, consumer)| Some((request?.id, consumer))).collect::<Vec<_>>();
        let source = |owner: &Segment, member: &Member| {
            let made = version(owner, member.release);
            let fitting = member.fits.iter().filter_map(|release| version(owner, *release)).chain(made).collect::<Vec<_>>();
            fitting.iter().copied().find(|id| recorded.iter().any(|(staying, _)| staying == id)).or(made).or_else(|| fitting.first().copied())
        };
        let members = self.replicas.iter().flat_map(|(process, replicas)| replicas.members.iter().filter_map(move |(name, member)| Some((source(process.root(), member)?, (name.as_str(), member)))));
        let members = members.collect::<Vec<_>>();
        let copies = members.iter().filter_map(|(id, (_, member))| Some((*id, Consumer::of(member.service)?)));
        let restored = self.restoring().flat_map(|owner| self.records.iter().filter(move |(address, _)| address.root() == owner)).filter_map(|(_, record)| Some((record.basis()?, Consumer::Recovery)));
        let returning = self.returnable().map(|id| (id, Consumer::Rollback));
        let planned = self.applicable_plans().flat_map(|plan| plan.releases.iter().map(move |release| (*release, Consumer::Plan { id: plan.revision.id })));
        let importing = self.waiting.values().map(|release| (release.request.id, Consumer::Import));
        let open = match jobs {
            OpenJobs::Unread => {
                let is_settled = |app: &Address, id: &Uuid| self.without_jobs.get(app).is_some_and(|settled| settled.contains(id));
                let unread = self.archived().filter(|(app, request)| receives_jobs(&request.work) && !is_settled(app, &request.id));
                unread.map(|(_, request)| (request.id, Consumer::UnreadJobs)).collect::<Vec<_>>()
            }
            OpenJobs::Read(work) => {
                let is_leaving = |origin: &WorkerOrigin| makers(&programs, origin).iter().all(|maker| recorded.iter().all(|(staying, _)| staying != maker));
                let waiting = work.iter().filter(|runs| runs.needs(is_leaving)).flat_map(|runs| runs.origins.iter().map(move |origin| (origin, &runs.queue)));
                waiting.flat_map(|(origin, queue)| makers(&programs, origin).into_iter().map(move |id| (id, Consumer::Jobs { queue: queue.clone() }))).collect()
            }
        };
        let consumers = chain!(recorded.iter().cloned(), copies, restored, returning, planned, importing, open).map(|(id, consumer)| (id, [consumer]));
        let consumers = grouped::<_, _, BTreeSet<_>>(consumers);
        let retained = programs.iter().filter_map(|&(owner, request)| {
            let consumers = NEBTreeSet::try_from_set(consumers.get(&request.id)?.clone())?;
            let members = members.iter().filter(|(id, _)| *id == request.id).map(|&(_, member)| member).collect();
            Some(Retained { owner: owner.clone().into(), request, consumers, members })
        });
        retained.collect()
    }

    #[must_use]
    pub fn retired(&self, jobs: &OpenJobs) -> Vec<(&Address, &Request<Infrastructure>)> {
        let retained = self.retained(jobs).iter().map(|entry| entry.request.id).collect::<BTreeSet<_>>();
        self.archived().filter(|(_, request)| !retained.contains(&request.id)).collect()
    }

    #[must_use]
    pub fn without_jobs(&self, jobs: &OpenJobs) -> BTreeSet<Uuid> {
        let needed = self.retained(jobs).iter().filter(|release| release.runs()).map(|release| release.request.id).collect::<BTreeSet<_>>();
        let copied = self.replicas.iter().flat_map(|(process, replicas)| replicas.members.values().map(move |member| (process.root(), member.release))).collect::<BTreeSet<_>>();
        let is_copied = |app: &Address, request: &Request<Infrastructure>| copied.contains(&(app.root(), request.release.unwrap_or(request.id)));
        let settled = self.archived().filter(|(app, request)| receives_jobs(&request.work) && !needed.contains(&request.id) && !is_copied(app, request));
        settled.map(|(_, request)| request.id).collect()
    }

    pub(crate) fn images_on(&self, machine: &Name) -> impl Iterator<Item = (&Segment, &Digest)> {
        let is_here = move |on: &ComputeTarget| on.try_as_machine_ref().is_some_and(|on| on.name() == machine);
        self.programs().flat_map(move |(owner, request)| images(request).filter(move |(on, _)| is_here(on)).map(move |(_, digest)| (owner, digest)))
    }

    fn programs(&self) -> impl Iterator<Item = (&Segment, &Request<Infrastructure>)> {
        let recorded = self.records.iter().flat_map(|(address, record)| record.latest.iter().chain(&record.current).map(move |request| (address.root(), request)));
        let programs = recorded.filter(|(_, request)| matches!(request.work, Work::Release(_) | Work::Container(_) | Work::Daemon(_)));
        let waiting = self.waiting.iter().map(|(app, release)| (app, &release.request));
        programs.chain(self.archived().chain(waiting).map(|(app, request)| (app.root(), request))).unique_by(|(_, request)| request.id)
    }

    fn restoring(&self) -> impl Iterator<Item = &Segment> {
        let restored = self.records.values().filter_map(|record| Restoration::work(&record.open()?.work)).flat_map(|restoration| &restoration.entries).flat_map(|entry| &entry.owners);
        let awaiting = self.conditions.values().flat_map(|condition| condition.awaiting.values()).flat_map(|archive| &archive.owners);
        restored.chain(awaiting).map(Address::root).unique()
    }

    // --- [ROLLBACK]

    pub(crate) fn previous(&self) -> Option<Committed> { if self.releases.pending().is_some() { self.releases.history().next() } else { self.earlier() } }

    fn returnable(&self) -> impl Iterator<Item = Uuid> {
        let resumed = self.releases.returning().map(|(target, _)| target);
        let chosen = resumed.and_then(|target| self.releases.history().find(|committed| committed.release.revision.id == target));
        let whole = chain!(self.previous(), self.earlier(), chosen).flat_map(|committed| committed.apps.into_values());
        let is_replaced = move |(app, request): &(&Address, &Request<Infrastructure>)| self.work(&app.child(Segment::Release)).is_some_and(|current| request.work != *current);
        let former = self.released().filter(is_replaced).unique_by(|(app, _)| *app).map(|(_, request)| request.id);
        chain!(whole, former, resumed)
    }
}

fn images(request: &Request<Infrastructure>) -> impl Iterator<Item = (&ComputeTarget, &Digest)> {
    let container = Container::work(&request.work).and_then(|container| container.on.as_ref().zip(container.image.as_ref()));
    container.map(|(on, image)| (on, &image.digest)).into_iter().chain(ReleaseVersion::read(request).into_iter().flat_map(|version| version.images))
}

fn makers(programs: &[(&Segment, &Request<Infrastructure>)], WorkerOrigin { process, release }: &WorkerOrigin) -> Vec<Uuid> {
    let (process, release) = (process.parse::<Address>().ok(), release.parse::<Uuid>().ok());
    let made = programs.iter().filter(|(_, request)| release == Some(request.release.unwrap_or(request.id)));
    let (own, others) = made.map(|(root, request)| (*root, request.id)).partition::<Vec<_>, _>(|(root, _)| process.as_ref().is_some_and(|process| process.root() == *root));
    if own.is_empty() { others } else { own }.into_iter().map(|(_, id)| id).collect()
}

fn receives_jobs(work: &Work) -> bool {
    let is_received = |request: &resource::Request| matches!(request, resource::Request::Stream(_)) || matches!(request.queue_role(), Some(Role::Private | Role::Receiver));
    Contents::work(work).is_some_and(|contents| contents.app.resources.values().any(is_received))
}
