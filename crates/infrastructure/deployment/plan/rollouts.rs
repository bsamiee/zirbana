use core::fmt;
use core::num::NonZero;
use std::collections::{BTreeMap, BTreeSet};

use itertools::{AllEqualValueError, Either, EitherOrBoth, Itertools};
use uuid::Uuid;
use zirbana::errors::{Site, prefixed};
use zirbana::names::Name;
use zirbana::quantities::Duration;
use zirbana::reference::{Address, ComputeTarget, Id, Kind, Segment};
use zirbana_placement::resources::Run;
use zirbana_postgres::schema::catalog::Compatibility;
use zirbana_provisioning::graph::Action;
use zirbana_rollouts::copies::{Member, Place, Split, Version, Versions, Weight, Workload};
use zirbana_rollouts::rollout::{Bake, Limits, Strategy};

use super::graph::Planning;
use super::inventory::Findings;
use crate::DeploymentError;
use crate::errors::failure::report;
use crate::host::{boxed, each};
use crate::notes::Note;
use crate::state::release::Contents;
use crate::state::work::Work;
use crate::state::work::observed::Observed;
use crate::state::work::steps::StepKind;
use crate::state::work::workloads::{Exclusive, Process};

// --- [TYPES] ---------------------------------------------------------------------------

// --- [SCHEDULE]

#[report(Clone, PartialEq, Eq)]
#[serde(tag = "kind")]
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
                let steps = strategy.weights(programs.iter().map(|program| &program.workload)).into_iter().map(|weight| Step {
                    weight,
                    copies: programs.iter().map(|program| (program.name.clone(), program.workload.outlook(Split::Both(weight)).copies)).collect(),
                    undecided: undecided.get(&weight).copied(),
                });
                let interrupted = programs.iter().filter(|program| !program.contentions.is_empty()).map(|program| (program.name.clone(), program.contentions.clone()));
                Self::Replacement(Replacement { steps: steps.collect(), bake: strategy.bake, interrupted: interrupted.collect(), conflicts })
            }
        }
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

#[report(Clone, PartialEq, Eq)]
pub struct Replacement {
    pub steps: Vec<Step>,
    pub bake: Option<Bake<Duration>> = None,
    pub interrupted: BTreeMap<Name, BTreeSet<Contention>> = BTreeMap::new(),
    pub conflicts: BTreeMap<Address, SchemaConflict> = BTreeMap::new(),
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
            let is_exclusive = contentions.iter().any(|contention| matches!(contention, Contention::Exclusive(_)));
            let leaving = if is_exclusive { "all former copies on a machine stop before a new one starts there" } else { "a former copy stops before its successor starts" };
            write!(out, "\n  {process} interrupts its service, as {leaving}: {}", contentions.iter().format(", "))
        })?;
        conflicts.iter().try_for_each(|(database, conflict)| match conflict {
            SchemaConflict::Unrecorded => write!(out, "\n  nobody recorded what the former version uses in {database}, so it may not work with the changed schema"),
            SchemaConflict::Incompatible(obstacles) =>
                write!(out, "\n  the former version cannot return, as it does not work with the changed schema of {database}: {}", obstacles.iter().format(", ")),
        })
    }
}

#[report(Clone, PartialEq, Eq)]
pub struct Step {
    pub weight: Weight,
    pub copies: BTreeMap<Name, Versions<usize>>,
    pub undecided: Option<Undecided> = None,
}

impl fmt::Display for Step {
    fn fmt(&self, out: &mut fmt::Formatter<'_>) -> fmt::Result {
        let Self { weight, copies, undecided } = self;
        let copies = copies.iter().format_with(", ", |(process, Versions { candidate, stable }), out| out(&format_args!("{process} {candidate} new and {stable} former")));
        write!(out, "{weight}: {copies}{}", prefixed("\n    ", undecided.as_ref()))
    }
}

#[report(Clone, Copy, PartialEq, Eq, derive_more::Display)]
pub enum Undecided {
    #[display("its limits need {_0} at the present traffic")]
    Until(Duration),
    #[display("no time decides its limits with what was measured of the version that runs")]
    Forever,
}

#[report(Clone, PartialEq, Eq, PartialOrd, Ord, derive_more::Display)]
pub enum Contention {
    #[display("no place has room for one more")]
    Capacity,
    #[display("`surge` allows no copy beside it")]
    Surge,
    #[display("{_0}")]
    #[serde(untagged)]
    Exclusive(Exclusive),
}

#[report(Clone, PartialEq, Eq)]
pub enum SchemaConflict {
    Unrecorded,
    Incompatible(Vec<String>),
}

// --- [FORECASTING]

struct Program<'plan> {
    name: &'plan Name,
    address: Address,
    release: Option<Uuid>,
    contentions: BTreeSet<Contention>,
    workload: Workload<ComputeTarget, ()>,
}

impl Planning<'_> {
    pub(super) async fn rollouts(self) -> Result<(BTreeMap<Name, Rollout>, Findings), DeploymentError> {
        let forecasts = each(&self.contents, self.run.parallel, async |(name, contents)| {
            let (rollout, findings) = self.rollout(contents).await?;
            Ok((rollout.map(|rollout| (name.clone(), rollout)), findings))
        });
        let (rollouts, mut findings): (Vec<_>, Findings) = DeploymentError::collected(forecasts.await)?;
        let rollouts = rollouts.into_iter().flatten().collect();
        findings.extend([boxed(|| self.cluster_answers(&rollouts)).await]);
        Ok((rollouts, findings))
    }

    async fn rollout(&self, contents: &Contents) -> Result<(Option<Rollout>, Findings), DeploymentError> {
        let app = &contents.app.id;
        let released = self.state.work_of::<Contents>(&Address::from(app).child(Segment::Release));
        let strategy = contents.strategy().cloned().unwrap_or_default();
        let programs = self.programs(app, &strategy)?;
        let (undecided, unread) = match self.undecided(app, &programs, &strategy).await {
            Ok(undecided) => (undecided, None),
            Err(error) => (BTreeMap::new(), Some(Note::UnreadTraffic { app: app.into(), reason: error.to_string() })),
        };
        let compared = released.into_iter().flat_map(|released| &released.schemas).filter_map(|(owner, digest)| {
            let Some(Observed::Database(database)) = &self.inventory.observations.get(owner)?.observed else { return None };
            Some((owner, database.compatibility.get(digest)?))
        });
        let (conflicts, widened): (BTreeMap<_, _>, Vec<_>) = compared.partition_map(|(owner, compatibility)| match compatibility {
            Compatibility::Compatible { widened } => Either::Right((owner, widened)),
            Compatibility::Incompatible(obstacles) => Either::Left((owner.clone(), SchemaConflict::Incompatible(obstacles.iter().map(ToString::to_string).collect()))),
            Compatibility::Unrecorded => Either::Left((owner.clone(), SchemaConflict::Unrecorded)),
        });
        let incompatible = conflicts.iter().filter_map(|(database, conflict)| match conflict {
            SchemaConflict::Incompatible(obstacles) => Some(format!("{database}: {}", obstacles.iter().format(", "))),
            SchemaConflict::Unrecorded => None,
        });
        let incompatible = incompatible.collect_vec();
        let rollout = Rollout::new(&programs, &strategy, &undecided, conflicts);
        let rollout = (released != Some(contents) || rollout != Rollout::Unchanged).then_some(rollout);
        let widened = widened.into_iter().filter(|(_, objects)| rollout.is_some() && !objects.is_empty());
        let widened = widened.map(|(owner, objects)| Note::WidenedSchema { app: app.into(), database: owner.clone(), objects: objects.iter().map(ToString::to_string).collect() });
        let is_stepped = matches!(&rollout, Some(Rollout::Replacement(Replacement { steps, .. })) if steps.len() > 1);
        let refused = (is_stepped && !incompatible.is_empty()).then(|| {
            let reason = "cannot be released in steps, as the version that runs does not work with the changed schema beside the new one";
            DeploymentError::from(Site::from(app).refuse(format!("{reason} ({}). Leave out `steps`, or keep what that version uses", incompatible.iter().format("; "))))
        });
        let findings = widened.chain(unread).map(Findings::from).chain(refused.map(Findings::from)).collect();
        Ok((rollout, findings))
    }

    fn programs(&self, app: &Id<{ Kind::App }>, strategy: &Strategy<Duration>) -> Result<Vec<Program<'_>>, DeploymentError> {
        let recorded = self.state.records.iter().filter_map(|(address, record)| Some((address, &record.current.as_ref().filter(|request| request.action != Action::Remove)?.work)));
        let (next, former) = (processes(self.works.iter(), app.name()), processes(recorded, app.name()));
        let versions = next.iter().merge_join_by(&former, |(name, _), (other, _)| name.cmp(other));
        let programs = versions.map(|pair| {
            let (&name, _) = pair.reduce(|next, _| next);
            let (serving, only, former) = match pair.map_any(|(_, &next)| next, |(_, &former)| former) {
                EitherOrBoth::Both(next, former) if !next.replaces(former) => return Ok(None),
                EitherOrBoth::Both(next, former) => (&next.run, None, Some(&former.run)),
                EitherOrBoth::Left(next) => (&next.run, Some(Version::Candidate), None),
                EitherOrBoth::Right(former) => (&former.run, Some(Version::Stable), Some(&former.run)),
            };
            let address = Address::from(app).child(Segment::Process(name.clone()));
            let desired = serving.on.copies();
            let surge = strategy.surge(desired);
            let replaced = former.filter(|_| only.is_none() && desired > 0);
            let is_beside = |former: &&Run| serving.on.running().any(|(on, _)| matches!(on, ComputeTarget::Machine(_)) && former.on.on(on).is_some());
            let exclusive = replaced.filter(is_beside).map_or_default(|former| {
                let of = |run: &Run| Exclusive::of(run, |volume| self.environment.is_shared(volume));
                let kept = self.state.volumes.mounted_by(&address).map(|(point, _)| Exclusive::ImageVolume(point.path.clone()));
                (&of(serving) & &of(former)).into_iter().chain(kept).collect::<BTreeSet<_>>()
            });
            let is_observed = |target: &ComputeTarget| target.try_as_machine_ref().is_none_or(|machine| self.inventory.host(machine.name()).is_some());
            let is_placeable = replaced.is_some() && surge > 0 && exclusive.is_empty() && serving.on.0.keys().all(is_observed);
            let beside = is_placeable.then(|| self.placement.surge(&address, surge, None)).transpose()?;
            let standing = former.map_or_default(|former| {
                let replicas = self.state.replicas.get(&address);
                replicas.map_or_else(|| former.on.clone(), |replicas| replicas.present().map(|member| (member.on.clone(), member.copies.count())).collect())
            });
            let places = serving.on.0.keys().chain(standing.0.keys()).collect::<BTreeSet<_>>().into_iter().map(|target| {
                let [desired, present] = [&serving.on, &standing].map(|copies| copies.on(target).map_or(0, NonZero::get));
                let room = if desired > 0 && exclusive.is_empty() { beside.as_ref().map(|beside| beside.on(target).map_or(0, NonZero::get)) } else { Some(0) };
                (target.clone(), Place { desired, room, is_exclusive: !exclusive.is_empty(), members: Versions { candidate: Vec::new(), stable: vec![Member { id: (), .. }; present] } })
            });
            let workload = Workload { desired, surge, only, places: places.collect() };
            let is_full = beside.is_some_and(|beside| beside.copies() == 0).then_some(Contention::Capacity);
            let is_alone = replaced.filter(|_| surge == 0).map(|_| Contention::Surge);
            let release = self.state.current(&address).and_then(|request| request.release);
            Ok(Some(Program { name, address, release, contentions: exclusive.into_iter().map(Contention::Exclusive).chain(is_full).chain(is_alone).collect(), workload }))
        });
        programs.filter_map(Result::transpose).collect()
    }

    async fn undecided(&self, app: &Id<{ Kind::App }>, programs: &[Program<'_>], strategy: &Strategy<Duration>) -> Result<BTreeMap<Weight, Undecided>, DeploymentError> {
        let is_compared = strategy.bake.is_some_and(|bake| bake.limits().errors.is_some() || bake.limits().latency.is_some());
        let judged = programs.iter().filter(|program| is_compared && program.workload.only.is_none() && self.placement.is_routed(&program.address)).collect_vec();
        let releases = judged.iter().filter_map(|program| program.release).unique();
        let read = each(releases, self.run.parallel, async |release| Ok((release, self.serving(app, release).await?))).await;
        let read = DeploymentError::collected::<_, BTreeMap<_, _>>(read)?;
        let samples = judged.iter().map(|program| program.release.and_then(|release| read.get(&release)?.get(&program.address)).cloned().unwrap_or_default()).collect_vec();
        let undecidable = strategy.undecidable(judged.iter().map(|program| &program.workload), &samples, self.environment.effective_collection().every.into());
        let decided = |needed: Option<core::time::Duration>| needed.and_then(|needed| Duration::try_from(needed).ok()).map_or(Undecided::Forever, Undecided::Until);
        Ok(undecidable.into_iter().map(|(weight, needed)| (weight, decided(needed))).collect())
    }
}

// --- [OPERATIONS] ----------------------------------------------------------------------

fn processes<'plan>(works: impl Iterator<Item = (&'plan Address, &'plan Work)>, app: &Name) -> BTreeMap<&'plan Name, &'plan Process> {
    let processes = works.filter_map(|(address, work)| match StepKind::of(address)? {
        StepKind::Process(owner, name) if owner == app => Some((name, work.of::<Process>().filter(|process| !process.run.trigger.is_task())?)),
        _ => None,
    });
    processes.collect()
}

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
