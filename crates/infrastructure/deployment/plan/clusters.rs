use core::num::NonZero;
use std::collections::{BTreeMap, BTreeSet};

use bollard::models::ImageConfig;
use futures::future::{OptionFuture, join_all};
use itertools::{Either, Itertools};
use oci_spec::image::Digest;
use uuid::Uuid;
use zirbana::app::source::Source;
use zirbana::cluster::Cluster;
use zirbana::names::Name;
use zirbana::program::Destination;
use zirbana::reference::{Address, ComputeTarget, ProcessReference, Segment};
use zirbana::route::{Ingress, Visibility};
use zirbana_kubernetes::claims::Claim;
use zirbana_kubernetes::program::{self, Exposure, File};
use zirbana_kubernetes::proposal::Finding;
use zirbana_placement::resources::Run;
use zirbana_registry::PinnedImage;
use zirbana_service_manager::supervision::OnChange;

use super::graph::Assignment;
use super::inventory::Findings;
use super::notes::{Guarantee, Note};
use super::rollouts::Rollout;
use crate::DeploymentError;
use crate::application::image::Runnable;
use crate::application::pods;
use crate::clusters::{service_name, version};
use crate::containers::pinned;
use crate::containers::volumes::claims;
use crate::definition::values::{Program, mode};
use crate::state::Snapshot;
use crate::state::release::{Contents, ReleaseVersion};
use crate::state::work;

// --- [TYPES] ---------------------------------------------------------------------------

struct Start<'plan> {
    contents: &'plan Contents,
    run: Run<()>,
    program: Program<'plan>,
    copies: usize,
}

impl Start<'_> {
    fn guarantees(&self) -> BTreeSet<Guarantee> {
        let Self { run, program, copies, .. } = self;
        let is_kept = program.inputs().iter().any(|input| matches!(input.destination, Destination::File(_, file) if file.change != OnChange::Restart));
        let guarantees = [
            (*copies > 1, Guarantee::Spread),
            (*copies == 1, Guarantee::Sole),
            (run.port.is_some(), Guarantee::Drain),
            (is_kept, Guarantee::Reload),
            (run.keep.live.is_some(), Guarantee::Liveness),
            (run.published.is_some(), Guarantee::Loopback),
        ];
        guarantees.into_iter().filter_map(|(holds, guarantee)| holds.then_some(guarantee)).collect()
    }
}

enum Object<'plan> {
    Program(Box<Start<'plan>>),
    Claim(Claim),
    Service(&'plan ProcessReference, NonZero<u16>),
}

struct Clusters<'plan> {
    assignment: &'plan Assignment<'plan>,
    state: &'plan Snapshot,
}

impl Clusters<'_> {
    async fn image(&self, contents: &Contents, on: &ComputeTarget) -> Result<(Option<PinnedImage>, Option<ImageConfig>), DeploymentError> {
        let serving = self.state.record(&Address::from(&contents.app.id).child(Segment::Release)).and_then(|record| ReleaseVersion::read(record.current.as_ref()?));
        let image = match &contents.app.source {
            Source::Image(image) => Some(pinned(&image.reference)),
            Source::Base(_) | Source::Files(_) | Source::Dockerfile(_) => serving.and_then(|serving| serving.published(on)),
        };
        let registry = self.assignment.registry()?;
        let published = OptionFuture::from(image.as_ref().map(async |image| Runnable::published(&registry, &image.reference).await)).await.and_then(Result::ok);
        let awaited = || {
            let digest = format!("sha256:{:064x}", 0).parse::<Digest>().ok()?;
            Some(PinnedImage::new(contents.repository.as_deref()?.as_ref(), digest))
        };
        Ok((image.or_else(awaited), published.map(|published| published.config)))
    }

    async fn findings(&self, cluster: &Cluster, object: &Object<'_>) -> Result<(Vec<Finding>, bool), DeploymentError> {
        let is_installed = cluster.k3s().is_none() || self.state.outputs::<work::clusters::Cluster>(&Address::from(&cluster.id)).is_some();
        if !is_installed {
            return Ok((Vec::new(), true));
        }
        let namespace = self.assignment.namespace(&cluster.id, self.state).await?;
        let Start { contents, run, program, copies } = match object {
            Object::Program(start) => start.as_ref(),
            Object::Claim(claim) => return Ok((namespace.propose_claim(claim).await?, true)),
            Object::Service(process, port) => return Ok((namespace.propose_external(&service_name(process), *port).await?, true)),
        };
        let (Some(image), config) = self.image(contents, &cluster.id.clone().into()).await? else { return Ok((Vec::new(), true)) };
        let is_published = config.is_some();
        let files = program.inputs().iter().filter_map(|input| {
            let Destination::File(path, file) = input.destination else { return None };
            Some((path.to_owned(), File { contents: Vec::<u8>::new().into(), mode: u16::try_from(mode(&input.content, file)).unwrap_or(0o600) }))
        });
        let outline = pods::outline(&contents.app, run, image, &config.unwrap_or_default(), Exposure::Nodes, &self.state.volumes)?;
        let version = version(&namespace, &run.process, Uuid::new_v4());
        let workload = version.workload(&program::Program { files: files.collect(), ..outline });
        Ok((version.propose(&workload, u16::try_from(*copies).unwrap_or(u16::MAX)).await?, is_published))
    }

    async fn answer(&self, subject: Address, on: &Cluster, object: Object<'_>) -> Findings {
        let mut findings = Findings::default();
        let (answers, is_published) = findings.settle(subject.clone(), self.findings(on, &object).await).unwrap_or_default();
        let answers = answers.into_iter().filter(|answer| !matches!(answer, Finding::Absent(_)) && (is_published || !matches!(answer, Finding::Unreadable(_))));
        let (refused, told): (Vec<_>, Vec<_>) = answers.partition_map(|answer| match answer {
            Finding::Refused(refusal) if is_published => Either::Left(DeploymentError::from(refusal).at(subject.clone())),
            answer => Either::Right(answer.to_string()),
        });
        let guarantees = if let Object::Program(start) = &object { start.guarantees() } else { BTreeSet::new() };
        let cluster = Address::from(&on.id);
        let scheduled = (!guarantees.is_empty()).then(|| Note::Scheduled { process: subject.clone(), cluster: cluster.clone(), guarantees });
        findings.extend(refused);
        findings.extend(scheduled.into_iter().chain((!told.is_empty()).then_some(Note::ClusterFindings { subject, cluster, findings: told })));
        findings
    }
}

// --- [OPERATIONS] ----------------------------------------------------------------------

pub(super) async fn answers(assignment: &Assignment<'_>, rollouts: &BTreeMap<Name, Rollout>, state: &Snapshot) -> Findings {
    let placement = &assignment.placement;
    let starting = placement.processes.iter().filter(|run| !run.trigger.is_task()).filter_map(|run| {
        let (reference, app) = (&run.process, run.process.app.name());
        let contents = assignment.contents.get(app).filter(|_| rollouts.get(app).is_some_and(|rollout| *rollout != Rollout::Unchanged))?;
        let process = contents.app.process(&reference.process)?;
        let program = assignment.values().process(&contents.app, (&reference.process, process));
        let start = Start { contents, run: Run::of(&contents.app, reference.clone(), process), program, copies: run.on.copies() };
        Some((run.address(), run.on.clusters().next()?, Object::Program(Box::new(start))))
    });
    let unclaimed = placement.resources.volumes.iter().filter(|volume| !state.volumes.named.contains_key(&volume.id));
    let claims = unclaimed.filter_map(|volume| Some((Address::from(&volume.id), volume.on.clusters().next()?, Object::Claim(claims::declared(&state.volumes, volume).ok()?))));
    let calling = placement.dependencies.calls().filter_map(|(called, caller)| Some((placement.run(caller)?.on.clusters().next()?, placement.run(called)?)));
    let public = placement.routes.iter().filter(|routed| routed.route.visibility == Visibility::Public && routed.route.edge.is_none());
    let gateways = assignment.environment.ingress.iter().flat_map(Ingress::gateways).collect_vec();
    let entering = public.filter_map(|routed| placement.run(routed.route.target.declared()?)).cartesian_product(&gateways).map(|(run, gateway)| (&gateway.cluster, run));
    let outside = calling.chain(entering).filter(|(_, run)| run.on.machines().next().is_some()).unique_by(|(on, run)| (*on, &run.process));
    let services = outside.filter_map(|(on, run)| Some((run.address(), on, Object::Service(&run.process, run.port?))));

    let clusters = Clusters { assignment, state };
    let asked = starting.chain(claims).chain(services).filter(|_| !assignment.review.is_drift()).filter_map(|(subject, on, object)| Some((subject, assignment.find::<Cluster>(on)?, object)));
    join_all(asked.map(async |(subject, cluster, object)| clusters.answer(subject, cluster, object).await)).await.into_iter().collect()
}
