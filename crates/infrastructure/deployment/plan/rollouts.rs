use core::fmt;
use core::num::NonZero;
use std::collections::{BTreeMap, BTreeSet};
use std::error::Report;

use itertools::{AllEqualValueError, EitherOrBoth, Itertools};
use serde::Serialize;
use uuid::Uuid;
use zirbana::errors::{Refusal, Site};
use zirbana::names::Name;
use zirbana::quantities::Duration;
use zirbana::reference::{Address, ComputeTarget, Id, Kind, Segment};
use zirbana_placement::inventory::Evidence;
use zirbana_postgres::schema::catalog::Compatibility;
use zirbana_provisioning::graph::{Action, Interruption};
use zirbana_rollouts::copies::{Members, Place, Split, Version, Versions, Weight, Workload};
use zirbana_rollouts::rollout::{Bake, Limits, Strategy};

use super::graph::Assignment;
use super::inventory::{Inventory, demand, each};
use super::notes::Note;
use crate::DeploymentError;
use crate::network::connectivity::hosts::reported;
use crate::observation::{collection, comparison};
use crate::state::Snapshot;
use crate::state::release::Contents;
use crate::state::work::observed::Observed;
use crate::state::work::workloads::Process;
use crate::state::work::{Resource, Work};

// --- [TYPES] ---------------------------------------------------------------------------

// --- [ROLLOUTS]

#[derive(Debug, Clone, PartialEq, Eq, Serialize, schemars::JsonSchema)]
#[serde(tag = "kind", rename_all = "camelCase", rename_all_fields = "camelCase")]
pub enum Rollout {
    Unchanged,
    First { copies: BTreeMap<Name, usize> },
    Replacement(Replacement),
}

impl Rollout {
    fn new(programs: &[Program<'_>], strategy: &Strategy<Duration>, undecided: &BTreeMap<Weight, Undecided>, conflicts: BTreeMap<Address, SchemaConflict>) -> Self {
        match programs.iter().map(|program| program.workload.only).all_equal_value() {
            Err(AllEqualValueError(None)) | Ok(Some(Version::Stable)) => Self::Unchanged,
            Ok(Some(Version::Candidate)) => Self::First { copies: programs.iter().map(|program| (program.name.clone(), program.workload.desired)).collect() },
            Ok(None) | Err(AllEqualValueError(Some(_))) => {
                let fleet = programs.iter().map(|program| program.workload.clone()).collect_vec();
                let steps = strategy.weights(&fleet).map(|weight| Step {
                    weight,
                    copies: programs.iter().map(|program| (program.name.clone(), program.workload.outlook(Split::Both(weight)).0.into())).collect(),
                    undecided: undecided.get(&weight).copied(),
                });
                let interrupted = programs.iter().filter(|program| !program.contentions.is_empty()).map(|program| (program.name.clone(), program.contentions.clone()));
                Self::Replacement(Replacement { steps: steps.collect(), bake: strategy.bake, interrupted: interrupted.collect(), conflicts })
            }
        }
    }

    pub(super) fn refusal(&self, app: &Name) -> Option<Refusal> {
        let Self::Replacement(Replacement { steps, conflicts, .. }) = self else { return None };
        let incompatible = conflicts.iter().filter_map(|(database, conflict)| match conflict {
            SchemaConflict::Incompatible(obstacles) => Some(format!("{database}: {}", obstacles.iter().format(", "))),
            SchemaConflict::Unrecorded => None,
        });
        let incompatible = incompatible.collect_vec();
        (steps.len() > 1 && !incompatible.is_empty()).then(|| {
            let reason = "cannot be released in steps, as the version that runs does not work with the changed schema beside the new one";
            Site::from(Segment::App(app.clone())).refuse(format!("{reason} ({}). Leave out `steps`, or keep what that version uses", incompatible.iter().format("; ")))
        })
    }
}

impl fmt::Display for Rollout {
    fn fmt(&self, out: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Unchanged => out.write_str("none, as no copy changes"),
            Self::First { copies } => write!(out, "all at once, as no former copy runs: {}", copies.iter().format_with(", ", |(process, copies), out| out(&format_args!("{process} {copies}")))),
            Self::Replacement(replacement) => write!(out, "{replacement}"),
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, schemars::JsonSchema)]
#[serde(rename_all = "camelCase")]
pub struct Replacement {
    pub steps: Vec<Step>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub bake: Option<Bake<Duration>>,
    #[serde(skip_serializing_if = "BTreeMap::is_empty")]
    pub interrupted: BTreeMap<Name, BTreeSet<Contention>>,
    #[serde(skip_serializing_if = "BTreeMap::is_empty")]
    pub conflicts: BTreeMap<Address, SchemaConflict>,
}

impl fmt::Display for Replacement {
    fn fmt(&self, out: &mut fmt::Formatter<'_>) -> fmt::Result {
        let Self { steps, bake, interrupted, conflicts } = self;
        match bake {
            Some(bake) => write!(out, "each step serves for {}{}", bake.time(), watched(bake)),
            None => out.write_str("each step ends once its copies are ready, and nothing compares the versions"),
        }?;
        steps.iter().try_for_each(|step| write!(out, "\n  {step}"))?;
        interrupted.iter().try_for_each(|(process, contentions)| {
            let leaving =
                if contentions.iter().any(Contention::is_exclusive) { "all former copies on a machine stop before a new one starts there" } else { "a former copy stops before its successor starts" };
            write!(out, "\n  {process} interrupts its service, as {leaving}: {}", contentions.iter().format(", "))
        })?;
        conflicts.iter().try_for_each(|(database, conflict)| match conflict {
            SchemaConflict::Unrecorded => write!(out, "\n  nobody recorded what the former version uses in {database}, so it may not work with the changed schema"),
            SchemaConflict::Incompatible(obstacles) =>
                write!(out, "\n  the former version cannot return, as it does not work with the changed schema of {database}: {}", obstacles.iter().format(", ")),
        })
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, schemars::JsonSchema)]
#[serde(rename_all = "camelCase")]
pub struct Step {
    pub weight: Weight,
    pub copies: BTreeMap<Name, VersionCopies>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub undecided: Option<Undecided>,
}

impl fmt::Display for Step {
    fn fmt(&self, out: &mut fmt::Formatter<'_>) -> fmt::Result {
        let Self { weight, copies, undecided } = self;
        write!(out, "{weight}: {}", copies.iter().format_with(", ", |(process, VersionCopies { candidate, stable }), out| out(&format_args!("{process} {candidate} new and {stable} former"))))?;
        undecided.iter().try_for_each(|undecided| write!(out, "\n    {undecided}"))
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, schemars::JsonSchema)]
pub struct VersionCopies {
    pub candidate: usize,
    pub stable: usize,
}

impl From<Versions<usize>> for VersionCopies {
    fn from(Versions { candidate, stable }: Versions<usize>) -> Self { Self { candidate, stable } }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, derive_more::Display, schemars::JsonSchema)]
#[serde(rename_all = "camelCase")]
pub enum Undecided {
    #[display("its limits need {_0} at the present traffic")]
    Until(Duration),
    #[display("no time decides its limits with what was measured of the version that runs")]
    Forever,
}

impl From<Option<core::time::Duration>> for Undecided {
    fn from(needed: Option<core::time::Duration>) -> Self { needed.and_then(|needed| Duration::try_from(needed).ok()).map_or(Self::Forever, Self::Until) }
}

#[derive(Debug, Clone, PartialEq, Eq, PartialOrd, Ord, Serialize, derive_more::Display, schemars::JsonSchema)]
#[serde(rename_all = "camelCase")]
pub enum Contention {
    #[display("both need host port {_0}")]
    Port(NonZero<u16>),
    #[display("both need a GPU")]
    Gpu,
    #[display("both write to {_0}")]
    Volume(Id<{ Kind::Volume }>),
    #[display("both write to the volume of the image at {_0}")]
    ImageVolume(String),
    #[display("no place has room for one more")]
    Capacity,
    #[display("`surge` allows no copy beside it")]
    Surge,
}

impl Contention {
    #[must_use]
    pub const fn is_exclusive(&self) -> bool {
        match self {
            Self::Port(_) | Self::Gpu | Self::Volume(_) | Self::ImageVolume(_) => true,
            Self::Capacity | Self::Surge => false,
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, schemars::JsonSchema)]
#[serde(rename_all = "camelCase")]
pub enum SchemaConflict {
    Unrecorded,
    Incompatible(Vec<String>),
}

impl SchemaConflict {
    fn of(compatibility: &Compatibility) -> Option<Self> {
        match compatibility {
            Compatibility::Compatible { .. } => None,
            Compatibility::Incompatible(obstacles) => Some(Self::Incompatible(obstacles.iter().map(ToString::to_string).collect())),
            Compatibility::Unrecorded => Some(Self::Unrecorded),
        }
    }
}

// --- [PROGRAMS]

struct Program<'plan> {
    name: &'plan Name,
    address: Address,
    release: Option<Uuid>,
    contentions: BTreeSet<Contention>,
    workload: Workload<&'plan ComputeTarget, ()>,
}

// --- [FORECASTS]

struct Forecast<'plan> {
    assignment: &'plan Assignment<'plan>,
    inventory: &'plan Inventory,
    state: &'plan Snapshot,
    evidence: Evidence,
}

impl<'plan> Forecast<'plan> {
    async fn app(&self, contents: &Contents) -> Result<(Option<Rollout>, Vec<Note>), DeploymentError> {
        let app = &contents.app.id;
        let released = self.state.work(&Address::from(app).child(Segment::Release)).and_then(Contents::work);
        let strategy = self.assignment.named.rollout(app).cloned().unwrap_or_default();
        let programs = self.programs(app, &strategy)?;
        let (undecided, unread) = match self.undecided(app, &programs, &strategy).await {
            Ok(undecided) => (undecided, None),
            Err(error) => (BTreeMap::new(), Some(Note::UnreadTraffic { app: app.into(), reason: Report::new(&error).to_string() })),
        };
        let compared = released.map_or_default(|released| released.schemas.as_slice()).iter().filter_map(|schema| {
            let Some(Observed::Database(database)) = &self.inventory.observations.get(&schema.owner)?.observed else { return None };
            Some((&schema.owner, database.compatibility.get(&schema.digest)?))
        });
        let compared = compared.collect_vec();
        let conflicts = compared.iter().filter_map(|&(owner, compatibility)| Some((owner.clone(), SchemaConflict::of(compatibility)?)));
        let rollout = Rollout::new(&programs, &strategy, &undecided, conflicts.collect());
        let rollout = (released != Some(contents) || rollout != Rollout::Unchanged).then_some(rollout);
        let widened = compared.iter().filter(|_| rollout.is_some()).filter_map(|&(owner, compatibility)| match compatibility {
            Compatibility::Compatible { widened } if !widened.is_empty() =>
                Some(Note::WidenedSchema { app: app.into(), database: owner.clone(), objects: widened.iter().map(ToString::to_string).collect() }),
            Compatibility::Compatible { .. } | Compatibility::Incompatible(_) | Compatibility::Unrecorded => None,
        });
        let notes = widened.chain(unread).collect();
        Ok((rollout, notes))
    }

    fn programs(&self, app: &Id<{ Kind::App }>, strategy: &Strategy<Duration>) -> Result<Vec<Program<'plan>>, DeploymentError> {
        let recorded = self.state.records.iter().filter_map(|(address, record)| Some((address, &record.current.as_ref().filter(|request| request.action != Action::Remove)?.work)));
        let (next, former) = (processes(self.assignment.works.iter(), app.name()), processes(recorded, app.name()));
        let versions = next.iter().merge_join_by(&former, |(name, _), (other, _)| name.cmp(other));
        let programs = versions.filter_map(|pair| {
            let (&name, _) = pair.reduce(|next, _| next);
            self.program(app, name, pair.map_any(|(_, &next)| next, |(_, &former)| former), strategy).transpose()
        });
        programs.collect()
    }

    fn program(
        &self,
        app: &Id<{ Kind::App }>,
        name: &'plan Name,
        versions: EitherOrBoth<&'plan Process, &'plan Process>,
        strategy: &Strategy<Duration>,
    ) -> Result<Option<Program<'plan>>, DeploymentError> {
        let (serving, only, former) = match versions {
            EitherOrBoth::Both(next, former) if !next.replaces(former) => return Ok(None),
            EitherOrBoth::Both(next, former) => (next, None, Some(former)),
            EitherOrBoth::Left(next) => (next, Some(Version::Candidate), None),
            EitherOrBoth::Right(former) => (former, Some(Version::Stable), Some(former)),
        };
        let address = Address::from(app).child(Segment::Process(name.clone()));
        let desired = serving.on.values().copied().map(NonZero::get).sum::<usize>();
        let surge = strategy.surge(desired);
        let replaced = former.filter(|_| only.is_none() && desired > 0);
        let is_exclusive = self.inventory.observations.get(&address).and_then(|observation| observation.effects).is_some_and(|(interruption, _)| interruption == Interruption::Service);
        let exclusive = replaced.filter(|_| is_exclusive).map_or_default(|former| contentions(serving, former, self.state.volumes.mounted_by(&address).map(|(point, _)| point.path.clone())));
        let is_observed = |target: &ComputeTarget| target.try_as_machine_ref().is_none_or(|machine| self.inventory.machines.get(machine.name()).is_some_and(|machine| machine.host.is_some()));
        let is_placeable = replaced.is_some() && surge > 0 && exclusive.is_empty() && serving.on.keys().all(is_observed);
        let beside = is_placeable.then(|| self.assignment.placement.surge(&address, surge, &self.evidence)).transpose()?;
        let beside = beside.map(|beside| beside.iter().flat_map(zirbana_placement::candidates::Assignment::targets).map(|(target, copies)| (target, copies.get())).collect::<BTreeMap<_, _>>());
        let standing = former.and_then(|_| self.state.replicas.get(&address)).map(|replicas| replicas.present().map(|member| (&member.on, member.copies.count())).into_grouping_map().sum());
        let recorded = |target: &ComputeTarget| former.and_then(|former| former.on.get(target)).map_or(0, |copies| copies.get());
        let present = |target: &ComputeTarget| standing.as_ref().map_or_else(|| recorded(target), |standing| standing.get(target).copied().unwrap_or_default());
        let former_targets = former.into_iter().flat_map(|former| former.on.keys()).chain(standing.iter().flat_map(|standing| standing.keys().copied()));
        let targets = serving.on.keys().chain(former_targets).collect::<BTreeSet<_>>();
        let places = targets.into_iter().map(|target| {
            let (desired, is_exclusive) = (serving.on.get(target).map_or(0, |copies| copies.get()), !exclusive.is_empty());
            let room = match &beside {
                _ if is_exclusive || desired == 0 => Some(0),
                beside => beside.as_ref().map(|beside| beside.get(target).copied().unwrap_or_default()),
            };
            (target, Place { desired, room, is_exclusive, members: Versions { candidate: Members::Count(0), stable: Members::Count(present(target)) } })
        });
        let workload = Workload { desired, surge, only, places: places.collect() };
        let is_full = beside.is_some_and(|beside| beside.is_empty()).then_some(Contention::Capacity);
        let is_alone = replaced.filter(|_| surge == 0).map(|_| Contention::Surge);
        let release = self.state.record(&address).and_then(|record| record.current.as_ref()?.release);
        Ok(Some(Program { name, address, release, contentions: exclusive.into_iter().chain(is_full).chain(is_alone).collect(), workload }))
    }

    async fn undecided(&self, app: &Id<{ Kind::App }>, programs: &[Program<'_>], strategy: &Strategy<Duration>) -> Result<BTreeMap<Weight, Undecided>, DeploymentError> {
        let Assignment { planner, placement, .. } = self.assignment;
        let is_compared = strategy.bake.is_some_and(|bake| bake.limits().errors.is_some() || bake.limits().latency.is_some());
        let judged = programs.iter().filter(|program| is_compared && program.workload.only.is_none() && placement.is_routed(&program.address)).collect_vec();
        let releases = judged.iter().filter_map(|program| program.release).unique();
        let read = each(releases, planner.bound, async |release| Ok((release, comparison::serving(&planner.operator, planner.named, app, release).await?))).await;
        let read = DeploymentError::collected(read)?.into_iter().collect::<BTreeMap<_, _>>();
        let samples = judged.iter().map(|program| program.release.and_then(|release| read.get(&release)?.get(&program.address)).cloned().unwrap_or_default());
        let (samples, fleet) = (samples.collect_vec(), judged.iter().map(|program| program.workload.clone()).collect_vec());
        Ok(strategy.undecidable(&fleet, &samples, collection::period(planner.named)).map(|(weight, needed)| (weight, needed.into())).collect())
    }
}

// --- [OPERATIONS] ----------------------------------------------------------------------

// --- [COPIES]

pub(super) async fn forecast(assignment: &Assignment<'_>, inventory: &Inventory, state: &Snapshot) -> Result<(BTreeMap<Name, Rollout>, Vec<Note>), DeploymentError> {
    let read = inventory.machines.iter().filter_map(|(name, machine)| Some((name, machine.host.as_ref()?, None)));
    let (observed, _) = demand::evidence(&assignment.operator.project, read, Some(state));
    let hosts = reported((assignment.operator.document, assignment.named), (inventory, Some(state)), |_| None);
    let forecast = Forecast { assignment, inventory, state, evidence: Evidence { hosts: hosts.into_values().collect(), ..observed } };
    let forecasts = each(&assignment.contents, assignment.bound, async |(name, contents)| {
        let (rollout, unread) = forecast.app(contents).await?;
        Ok((rollout.map(|rollout| (name.clone(), rollout)), unread))
    });
    let (rollouts, unread): (Vec<_>, Vec<_>) = DeploymentError::collected(forecasts.await)?.into_iter().unzip();
    Ok((rollouts.into_iter().flatten().collect(), unread.into_iter().flatten().collect()))
}

fn processes<'plan>(works: impl Iterator<Item = (&'plan Address, &'plan Work)>, app: &Name) -> BTreeMap<&'plan Name, &'plan Process> {
    let processes = works.filter_map(|(address, work)| match address.segments() {
        [Segment::App(owner), Segment::Process(name)] if owner == app => Some((name, Process::work(work).filter(|process| !process.run.is_task())?)),
        _ => None,
    });
    processes.collect()
}

fn contentions(next: &Process, former: &Process, image_volumes: impl Iterator<Item = String>) -> BTreeSet<Contention> {
    let port = next.published.filter(|port| former.published == Some(*port)).map(Contention::Port);
    let gpu = next.gpus.and(former.gpus).map(|_| Contention::Gpu);
    let mounted = former.mounts.values().collect::<BTreeSet<_>>();
    let volumes = next.mounts.values().filter(|volume| mounted.contains(volume)).cloned().map(Contention::Volume);
    port.into_iter().chain(gpu).chain(volumes).chain(image_volumes.map(Contention::ImageVolume)).collect()
}

// --- [REPORTS]

fn watched(bake: &Bake<Duration>) -> impl fmt::Display {
    fmt::from_fn(move |out| {
        let Limits { errors, latency, percentile, restarts, .. } = bake.limits();
        let limits =
            [errors.map(|share| format!("{share} more failed requests")), latency.map(|share| format!("{share} more latency at {percentile}")), restarts.map(|count| format!("{count} restarts"))];
        match limits.iter().flatten().collect_vec().as_slice() {
            [] => Ok(()),
            limits => write!(out, ", and for up to {} until these limits are decided: {}", bake.within(), limits.iter().format(", ")),
        }
    })
}
