use std::collections::{BTreeMap, BTreeSet};

use bollard::models::ImageConfig;
use futures::future::{OptionFuture, join_all, join3};
use itertools::{Either, Itertools};
use oci_spec::image::Digest;
use uuid::Uuid;
use zirbana::app::process::Process;
use zirbana::app::source::Source;
use zirbana::cluster::Cluster;
use zirbana::names::Name;
use zirbana::program::Destination;
use zirbana::reference::{Address, ComputeTarget, ProcessReference, Segment};
use zirbana::route::{Ingress, Visibility};
use zirbana_kubernetes::program::{Exposure, File, Program};
use zirbana_kubernetes::proposal::Finding;
use zirbana_placement::candidates;
use zirbana_placement::resources::Run;
use zirbana_registry::PinnedImage;
use zirbana_service_manager::supervision::OnChange;

use super::Review;
use super::graph::Assignment;
use super::notes::{Guarantee, Note};
use super::rollouts::Rollout;
use crate::DeploymentError;
use crate::application::pods;
use crate::clusters::{service_name, version};
use crate::containers::pinned;
use crate::containers::volumes::claims;
use crate::definition::values::mode;
use crate::state::Snapshot;
use crate::state::release::{Contents, ReleaseVersion};
use crate::state::work;

// --- [TYPES] ---------------------------------------------------------------------------

struct Start<'plan> {
    assignment: &'plan Assignment<'plan>,
    state: &'plan Snapshot,
    cluster: &'plan Cluster,
    contents: &'plan Contents,
    reference: &'plan ProcessReference,
    process: &'plan Process,
    copies: usize,
}

struct Answer {
    findings: Vec<Finding>,
    is_published: bool,
}

// --- [OPERATIONS] ----------------------------------------------------------------------

pub(super) async fn answers(assignment: &Assignment<'_>, rollouts: &BTreeMap<Name, Rollout>, state: &Snapshot) -> (Vec<DeploymentError>, Vec<Note>) {
    let starting = assignment.placement.processes.iter().filter(|run| !run.trigger.is_task() && !matches!(assignment.review, Review::Drift)).filter_map(|run| {
        let candidates::Assignment::Cluster { cluster, copies } = &run.on else { return None };
        let (reference, app) = (&run.process, run.process.app.name());
        let contents = assignment.contents.get(app).filter(|_| rollouts.get(app).is_some_and(|rollout| *rollout != Rollout::Unchanged))?;
        let cluster = assignment.named.clusters.iter().find(|held| held.id == *cluster)?;
        Some(Start { assignment, state, cluster, contents, reference, process: contents.app.process(&reference.process)?, copies: *copies })
    });
    let (started, claimed, attached) = join3(join_all(starting.map(async |start| start.described(start.answer().await))), claimed(assignment, state), attached(assignment, state)).await;
    let (refused, notes): (Vec<_>, Vec<_>) = started.into_iter().chain(claimed).chain(attached).unzip();
    (refused.into_iter().flatten().collect(), notes.into_iter().flatten().collect())
}

async fn claimed(assignment: &Assignment<'_>, state: &Snapshot) -> Vec<(Vec<DeploymentError>, Vec<Note>)> {
    let volumes = assignment.placement.resources.volumes.iter().filter(|volume| !state.volumes.named.contains_key(&volume.id) && !matches!(assignment.review, Review::Drift));
    let claims = volumes.filter_map(|volume| {
        let on = volume.on.iter().find_map(ComputeTarget::try_as_cluster_ref)?;
        let cluster = assignment.named.clusters.iter().find(|held| held.id == *on).filter(|cluster| is_installed(cluster, state))?;
        Some((Address::from(&volume.id), cluster, claims::declared(&state.volumes, volume).ok()?))
    });
    let answered = claims.map(async |(volume, cluster, claim)| {
        let proposing = async {
            let namespace = assignment.operator.connections(assignment.named).namespace_on(&cluster.id, state, None).await?;
            Ok::<_, DeploymentError>(namespace.propose_claim(&claim).await?)
        };
        let answer = proposing.await.map(|findings| Answer { findings, is_published: true });
        described((&volume, cluster), answer)
    });
    join_all(answered).await
}

async fn attached(assignment: &Assignment<'_>, state: &Snapshot) -> Vec<(Vec<DeploymentError>, Vec<Note>)> {
    let runs = assignment.placement.processes.iter().filter(|_| !matches!(assignment.review, Review::Drift)).map(|run| (Address::from(&run.process), run)).collect::<BTreeMap<_, _>>();
    let calling = assignment.placement.dependencies.calls().filter_map(|(called, caller)| {
        let candidates::Assignment::Cluster { cluster, .. } = &runs.get(caller)?.on else { return None };
        Some((cluster, *runs.get(called)?))
    });
    let public = assignment.placement.routes.iter().filter(|routed| routed.route.visibility == Visibility::Public && routed.route.edge.is_none());
    let gateways = assignment.named.ingress.iter().flat_map(Ingress::gateways).collect_vec();
    let entering = public.filter_map(|routed| runs.get(routed.route.target.declared()?)).cartesian_product(&gateways).map(|(run, gateway)| (&gateway.cluster, *run));
    let outside = calling.chain(entering).filter(|(_, run)| run.on.hosts().next().is_some());
    let outside = outside.filter_map(|(cluster, run)| Some(((cluster, &run.process), run.port?))).collect::<BTreeMap<_, _>>();
    let asked = outside.into_iter().filter_map(|((on, process), port)| {
        let cluster = assignment.named.clusters.iter().find(|held| held.id == *on).filter(|cluster| is_installed(cluster, state))?;
        Some((cluster, process, port))
    });
    let answered = asked.map(async |(cluster, process, port)| {
        let proposing = async {
            let namespace = assignment.operator.connections(assignment.named).namespace_on(&cluster.id, state, None).await?;
            Ok::<_, DeploymentError>(namespace.propose_external(&service_name(process), port).await?)
        };
        let answer = proposing.await.map(|findings| Answer { findings, is_published: true });
        described((&Address::from(process), cluster), answer)
    });
    join_all(answered).await
}

fn is_installed(cluster: &Cluster, state: &Snapshot) -> bool { cluster.k3s().is_none() || state.outputs::<work::clusters::Cluster>(&Address::from(&cluster.id)).is_some() }

fn described((subject, cluster): (&Address, &Cluster), answer: Result<Answer, DeploymentError>) -> (Vec<DeploymentError>, Vec<Note>) {
    let (findings, is_published, unanswered) = match answer {
        Ok(Answer { findings, is_published }) => (findings, is_published, None),
        Err(error) => (Vec::new(), true, Some(error.at(subject.clone()))),
    };
    let told = findings.into_iter().filter(|finding| !matches!(finding, Finding::Absent(_)) && (is_published || !matches!(finding, Finding::Unreadable(_))));
    let (refused, findings): (Vec<_>, Vec<_>) = told.partition_map(|finding| match finding {
        Finding::Refused(refusal) if is_published => Either::Left(DeploymentError::from(refusal).at(subject.clone())),
        finding => Either::Right(finding.to_string()),
    });
    let found = (!findings.is_empty()).then(|| Note::ClusterFindings { subject: subject.clone(), cluster: Address::from(&cluster.id), findings });
    (refused.into_iter().chain(unanswered).collect(), found.into_iter().collect())
}

impl Start<'_> {
    async fn answer(&self) -> Result<Answer, DeploymentError> {
        let Self { assignment, state, cluster, reference, copies, .. } = *self;
        let (image, config) = self.image().await?;
        let is_published = config.is_some();
        let Some(image) = image.filter(|_| is_installed(cluster, state)) else { return Ok(Answer { findings: Vec::new(), is_published }) };
        let namespace = assignment.operator.connections(assignment.named).namespace_on(&cluster.id, state, None).await?;
        let version = version(&namespace, reference, Uuid::new_v4());
        let program = self.program((image, &config.unwrap_or_default()))?;
        let findings = version.propose(&version.workload(&program), u16::try_from(copies).unwrap_or(u16::MAX)).await?;
        Ok(Answer { findings, is_published })
    }

    async fn image(&self) -> Result<(Option<PinnedImage>, Option<ImageConfig>), DeploymentError> {
        let Self { assignment, state, cluster, contents, .. } = *self;
        let (app, on) = (&contents.app, ComputeTarget::from(cluster.id.clone()));
        let serving = state.record(&Address::from(&app.id).child(Segment::Release)).and_then(|record| ReleaseVersion::read(record.current.as_ref()?));
        let image = match &app.source {
            Source::Image(image) => Some(pinned(&image.reference)),
            Source::Base(_) | Source::Files(_) | Source::Dockerfile(_) => serving.and_then(|serving| pods::released(&serving, &on)),
        };
        let registry = assignment.operator.registry()?;
        let published = OptionFuture::from(image.as_ref().map(async |image| pods::published(&registry, &image.reference).await)).await.and_then(Result::ok);
        let awaited = || {
            let digest = format!("sha256:{:064x}", 0).parse::<Digest>().ok()?;
            Some(PinnedImage::new(contents.repository.as_deref()?.as_ref(), digest))
        };
        Ok((image.or_else(awaited), published.map(|published| published.config)))
    }

    fn program(&self, image: (PinnedImage, &ImageConfig)) -> Result<Program, DeploymentError> {
        let Self { assignment, state, contents, reference, process, .. } = *self;
        let (app, run) = (&contents.app, Run::of(&contents.app, reference.clone(), process));
        let program = assignment.values().process(app, (&reference.process, process));
        let files = program.inputs().iter().filter_map(|input| {
            let Destination::File(path, file) = input.destination else { return None };
            Some((path.to_owned(), File { contents: Vec::<u8>::new().into(), mode: u16::try_from(mode(&input.content, file)).unwrap_or(0o600) }))
        });
        Ok(Program { files: files.collect(), ..pods::outline((app, process), &run, image, Exposure::Nodes, &state.volumes)? })
    }

    fn described(&self, answer: Result<Answer, DeploymentError>) -> (Vec<DeploymentError>, Vec<Note>) {
        let (process, guarantees) = (Address::from(self.reference), self.guarantees());
        let (refused, found) = described((&process, self.cluster), answer);
        let scheduled = (!guarantees.is_empty()).then(|| Note::Scheduled { process, cluster: Address::from(&self.cluster.id), guarantees });
        (refused, scheduled.into_iter().chain(found).collect())
    }

    fn guarantees(&self) -> BTreeSet<Guarantee> {
        let Self { assignment, contents, reference, process, copies, .. } = *self;
        let run = Run::of(&contents.app, reference.clone(), process);
        let program = assignment.values().process(&contents.app, (&reference.process, process));
        let is_kept = program.inputs().iter().any(|input| matches!(input.destination, Destination::File(_, file) if file.change != OnChange::Restart));
        let guarantees = [
            (copies > 1, Guarantee::Spread),
            (copies == 1, Guarantee::Sole),
            (run.port.is_some(), Guarantee::Drain),
            (is_kept, Guarantee::Reload),
            (run.keep.live.is_some(), Guarantee::Liveness),
            (run.published.is_some(), Guarantee::Loopback),
        ];
        guarantees.into_iter().filter_map(|(holds, guarantee)| holds.then_some(guarantee)).collect()
    }
}
