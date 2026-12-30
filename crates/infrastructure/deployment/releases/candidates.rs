use core::future::ready;
use core::pin::pin;
use std::collections::BTreeMap;
use std::error::Report;

use futures::future::join_all;
use futures::{StreamExt, stream};
use itertools::Itertools;
use nonempty_collections::nev;
use oci_spec::image::Digest;
use zirbana::machine::Machine;
use zirbana::reference::{Address, ComputeTarget, Id, Kind, Segment};
use zirbana_provisioning::record::Request;
use zirbana_registry::PinnedImage;
use zirbana_state::records::Fingerprint;

use crate::DeploymentError;
use crate::application::image::Runnable;
use crate::errors::refused;
use crate::host::Run;
use crate::operator::Operator;
use crate::state::release::{Contents, ReleaseVersion, RolloutStage, Running};
use crate::state::work::{self, Infrastructure, Resource};
use crate::state::{Claim, Snapshot};

// --- [OPERATIONS] ----------------------------------------------------------------------

pub(super) async fn fetch(run: &Run, operator: &Operator<'_>, claim: &Claim, machine: &Machine) -> Result<BTreeMap<Address, DeploymentError>, DeploymentError> {
    let (on, state) = (ComputeTarget::from(machine.id.clone()), run.bounded(async || operator.state().await).await?);
    let runs_here = |app: &Id<{ Kind::App }>| {
        let owner = Address::from(app);
        let mut replicas = state.replicas.iter().filter(|(process, _)| owner.contains(process));
        replicas.any(|(_, replicas)| replicas.places.contains_key(&on) || replicas.members.values().any(|member| member.on == on))
    };
    let open = state.rolling_apps().filter(runs_here).filter_map(|app| Some((Address::from(&app), state.versions(&app).1.candidate?)));
    let fetching = open.map(async |(app, candidate)| {
        let artifacts = app.child(Segment::Artifacts);
        let fetched = async {
            let image = run.bounded(async || image(operator, &state, &candidate, machine).await).await?;
            let digest = image.ok_or_else(|| refused(&artifacts, "neither a registry nor another machine has the image of its open release"))?;
            record(operator, claim, &app.child(Segment::Release), candidate.contents.identity, &BTreeMap::from([(on.clone(), digest)])).await
        };
        fetched.await.err().map(|error| (artifacts.clone(), error))
    });
    Ok(join_all(fetching).await.into_iter().flatten().collect())
}

pub(super) async fn record(operator: &Operator<'_>, claim: &Claim, release: &Address, identity: Fingerprint, images: &BTreeMap<ComputeTarget, Digest>) -> Result<(), DeploymentError> {
    let is_same = |request: &Request<Infrastructure>| Contents::work(&request.work).is_some_and(|contents| contents.identity == identity);
    let joined = |known: &BTreeMap<ComputeTarget, Digest>| known.iter().chain(images).map(|(on, digest)| (on.clone(), digest.clone())).collect::<BTreeMap<_, _>>();
    let recording = async |claim: &Claim| {
        let recorded = claim.record(release, |record| {
            let running = record.current.as_ref().filter(|request| is_same(request)).and_then(Running::read).cloned();
            if let Some((running, outputs)) = running.zip(record.outputs_mut()) {
                outputs.values = work::Outputs::Release(Running { images: joined(&running.images), ..running });
            }
            if let Some(open) = record.latest.as_mut().filter(|request| request.outcome.is_none() && is_same(request))
                && let Some(stage) = open.receipt.as_ref().and_then(Contents::receipt).cloned()
            {
                open.receipt = Some(RolloutStage { images: joined(&stage.images), ..stage }.into());
            }
        });
        Ok::<_, DeploymentError>(recorded.await?)
    };
    operator.briefly(claim, release, format_args!("record the images of {release}"), recording).await
}

async fn image(operator: &Operator<'_>, state: &Snapshot, version: &ReleaseVersion<'_>, machine: &Machine) -> Result<Option<Digest>, DeploymentError> {
    let docker = operator.docker(Some(machine.id.name()), state).await?;
    let platform = docker.daemon().await?.platform;
    if let Some(held) = Runnable::released((&docker, &platform), &operator.project, version, &machine.id.clone().into()).await? {
        return Ok(Some(held.reference.digest));
    }
    let stored = version.images.values().unique().filter_map(|digest| Some(PinnedImage::new(&version.contents.registry_images([digest]).next()?, digest.clone())));
    let pulling = stored.map(async |image| docker.acquire(&image, Some(&platform)).await.map(|_| image.digest.clone()));
    let (pulled, unread): (Vec<_>, Vec<_>) = join_all(pulling).await.into_iter().partition_result();
    if let Some(digest) = pulled.into_iter().next() {
        return Ok(Some(digest));
    }
    let others = version.images.keys().filter_map(ComputeTarget::try_as_machine_ref).filter(|other| **other != machine.id);
    let sending = others.map(async |other| {
        let holder = operator.docker(Some(other.name()), state).await?;
        let Some(held) = Runnable::released((&holder, &platform), &operator.project, version, &other.clone().into()).await? else { return Ok(None) };
        let digest = held.reference.digest;
        let names = holder.image(digest.as_ref(), Some(&platform)).await?.map_or_default(|image| image.names);
        let name = names.into_iter().next().unwrap_or_else(|| digest.to_string());
        docker.import_image(&holder.export_image(&name, &nev![platform.clone()]).await?, &platform).await?;
        Ok::<_, DeploymentError>(Some(digest))
    });
    let sent = stream::iter(sending).buffered(1).filter_map(|sent| {
        let sent = sent.inspect_err(|error| tracing::warn!(machine = %machine.id, error = %Report::new(error), "another machine could not send the image of an open release"));
        ready(sent.ok().flatten())
    });
    match (pin!(sent).next().await, unread.into_iter().next()) {
        (Some(digest), _) => Ok(Some(digest)),
        (None, Some(error)) => Err(error.into()),
        (None, None) => Ok(None),
    }
}
