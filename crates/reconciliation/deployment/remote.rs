use core::num::NonZero;
use std::collections::BTreeMap;
use std::path::PathBuf;

use age::x25519::Identity;
use futures::{StreamExt, stream};
use hmac_sha256::Hash;
use itertools::Itertools;
use jiff::Timestamp;
use nonempty_collections::NEVec;
use secrecy::ExposeSecret;
use zirbana_document::{Document, Environment, Id, Kind, Machine, Name, ROOT_KEY, Scheduling};
use zirbana_plan::{EngineHome, Hosting, Own, Placed, Resources, Subfolder, kept};
use zirbana_ssh::Connection;
use zirbana_state::{DeploymentIdentity, EnvironmentLock, EnvironmentState, EnvironmentStore, Holder, Revision, StateError, Store};
use zirbana_vendors::Accounts;
use zirbana_vendors::doppler::Secrets;

use crate::host::{Host, Run, printed, store};
use crate::plan::{Deployment, placed};
use crate::report::Plan;
use crate::services::Services;
use crate::{DeploymentError, Printed};

// --- [SERVICES] ------------------------------------------------------------------------

enum Storage {
    File(PathBuf),
    Bucket(Box<(Store, Identity)>),
}

impl Storage {
    async fn load(document: &Document, host: &Host, held: &Secrets) -> Result<Self, DeploymentError> {
        match &document.state {
            None => Ok(Self::File(kept(EngineHome::User(&host.home), Own::In(Subfolder::Store)))),
            Some(bucket) => {
                let root = held
                    .names
                    .get(ROOT_KEY)
                    .and_then(|value| value.expose_secret().trim().parse::<Identity>().ok())
                    .ok_or_else(|| DeploymentError::Unsupported { target: document.backend.clone(), reason: format!("{ROOT_KEY} must contain an age X25519 identity to open the state bucket") })?;
                Ok(Self::Bucket(Box::new((store(&document.backend, bucket).await?, root))))
            }
        }
    }

    fn at<'store>(&'store self, backend: &'store Name) -> EnvironmentStore<'store> {
        match self {
            Self::File(store) => EnvironmentStore::File { store, backend },
            Self::Bucket(bucket) => EnvironmentStore::Bucket { store: &bucket.0, root: &bucket.1 },
        }
    }
}

// --- [OPERATIONS] ----------------------------------------------------------------------

pub(crate) async fn access<'machine>(
    document: &Document,
    named: &Environment,
    host: &Host,
    held: &Secrets,
    accounts: &Accounts<'_>,
    machines: impl IntoIterator<Item = &'machine Machine>,
    bound: NonZero<usize>,
) -> Result<(BTreeMap<Name, Result<server::Access, DeploymentError>>, EnvironmentState), DeploymentError> {
    let mut machines = machines.into_iter().filter(|machine| machine.uses_ssh()).peekable();
    if machines.peek().is_none() {
        return Ok((BTreeMap::new(), EnvironmentState::default()));
    }
    let storage = Storage::load(document, host, held).await?;
    let state = storage.at(&document.backend).read(named.id.name()).await?;
    let project = zirbana_docker::project(&document.backend, named.id.name());
    let reached = stream::iter(machines)
        .map(async |machine| {
            let opened = server::observe(&project, machine, accounts, &held.names, &state).await;
            (machine.id.name().clone(), opened)
        })
        .buffer_unordered(bound.get())
        .collect()
        .await;
    Ok((reached, state))
}

pub(crate) async fn apply(run: &mut Run, document: &Document, named: &Environment, host: &Host, bound: NonZero<usize>) -> Result<(), DeploymentError> {
    let deadline = run.deadline();
    let deployment = run.bounded(async || Box::pin(placed(document, named, host, bound, deadline)).await).await?;
    printed(Printed::Plan, deployment.plan.to_string().as_bytes())?;
    let target = named.id.name();
    let needed = [
        (named.scheduling == Scheduling::Cluster, "K3s cluster deployment"),
        (named.machines.iter().any(|machine| !machine.uses_ssh()), "provider capacity without an existing server or a provisioning request"),
        (deployment.placement.resources.instances.iter().any(|part| matches!(part.placed.form, Hosting::Vendor(_))), "hosted service provisioning"),
        (!deployment.placement.routes.is_empty(), "public route deployment"),
        (!named.networks.is_empty(), "network provisioning"),
        (named.backup.is_some(), "scheduled bucket backups"),
    ];
    let absent = needed.into_iter().filter_map(|(applies, text)| applies.then_some(text)).join(", ");
    if !absent.is_empty() {
        return Err(DeploymentError::Unsupported { target: target.clone(), reason: format!("cannot apply {absent}") });
    }
    if deployment.partial {
        return Err(DeploymentError::PartialPlan);
    }
    let holder = Holder {
        user: rustix::process::getuid().as_raw().to_string(),
        host: rustix::system::uname().nodename().to_string_lossy().into_owned(),
        engine: semver::Version::parse(env!("CARGO_PKG_VERSION")).map_err(std::io::Error::other)?,
        command: format!("apply {target}"),
        started: host.started,
    };
    let storage = run.bounded(async || Storage::load(document, host, &deployment.held).await).await?;
    let (mut state, mut lock) = storage.at(&document.backend).open(target, &holder).await?;
    let Deployment { plan, machines, held, placement, .. } = deployment;
    let authenticated = Host { home: host.home.clone(), path: host.path.clone(), auth_config: held.docker_auth_config, doppler_token: None, started: host.started };
    let project = zirbana_docker::project(&document.backend, target);
    let mut work = machine::Work { project: &project, document, environment: named, host: &authenticated, runs: &placement.processes, bound, secrets: &held.names, active: None };
    let result = run.bounded(async || deploy(&mut work, &plan, machines, placement.resources, &mut state, &mut lock).await).await;
    recover(&mut work).await;
    match (result, lock.release().await) {
        (Err(failure), Err(error)) => {
            tracing::error!(%error, "could not release the environment lock");
            Err(failure)
        }
        (result, release) => result.and(release.map_err(DeploymentError::from)),
    }
}

async fn deploy(
    work: &mut machine::Work<'_>,
    plan: &Plan,
    mut machines: BTreeMap<Name, Connection>,
    resources: Resources<Id<{ Kind::Machine }>, Placed>,
    state: &mut EnvironmentState,
    lock: &mut EnvironmentLock<'_>,
) -> Result<(), DeploymentError> {
    let (document, named, bound) = (work.document, work.environment, work.bound);
    let mut fingerprint = Hash::new();
    fingerprint.update(plan.declaration()?);
    fingerprint.update(serde_json::to_vec(&named.postgres)?);
    let declared = hex::encode(fingerprint.finalize());
    let revision = state.pending.as_ref().filter(|pending| pending.fingerprint == declared).map_or_else(|| Revision::new(Timestamp::now()), |pending| pending.revision);
    let mut targets = named.machines.iter().map(|machine| (machine.id.name(), machine::Target::default())).collect::<BTreeMap<_, _>>();
    let Resources { instances, containers, mut daemons } = resources;
    daemons::dependencies(named.id.name(), &daemons)?;
    for instance in instances {
        let Hosting::Machine { member, on } = &instance.placed.form else { return Err(DeploymentError::Unplaced { environment: named.id.name().clone() }) };
        if let Some(prior) = state.volumes.get(instance.name())
            && prior != on.name()
        {
            return Err(DeploymentError::Unsupported { target: named.id.name().clone(), reason: format!("{} holds data on {prior}. Moving it to {on} requires a volume transfer", instance.name()) });
        }
        let target = targets.get_mut(on.name()).ok_or_else(|| DeploymentError::Unplaced { environment: on.name().clone() })?;
        target.instances.push(zirbana_plan::Instance { placed: *member, ..instance });
    }
    for container in containers {
        let target = targets.get_mut(container.on.name()).ok_or_else(|| DeploymentError::Unplaced { environment: container.on.name().clone() })?;
        target.containers.push(zirbana_document::Container { on: (), ..container });
    }
    let assigned = named
        .machines
        .iter()
        .map(|machine| {
            let id = &machine.id;
            let target = targets.remove(id.name()).ok_or_else(|| DeploymentError::Unplaced { environment: id.name().clone() })?;
            Ok::<_, DeploymentError>((machine, target))
        })
        .collect::<Result<Vec<_>, _>>()?;
    let project = work.project;
    let reviewed = stream::iter(&assigned)
        .map(async |(machine, target)| {
            let prepared = async {
                let routes = crate::work::routes(&target.instances, machine.id.name())?;
                let services = Services::resolve(project, &target.instances, &named.postgres, bound).await?;
                Ok::<_, DeploymentError>((machine, target, routes, services))
            }
            .await;
            prepared.map_err(|error| (machine.id.name().clone(), error))
        })
        .buffered(bound.get())
        .collect::<Vec<_>>()
        .await;
    let (reviewed, rejected): (Vec<_>, Vec<_>) = reviewed.into_iter().partition_result();
    NEVec::try_from_vec(rejected).map_or(Ok(()), |errors| Err(DeploymentError::Machines(errors)))?;
    state.record = core::mem::take(&mut state.record).place(assigned.iter().flat_map(|(_, target)| &target.instances))?;
    state.pending = Some(DeploymentIdentity { revision, fingerprint: declared });
    let mut failures = server::provision(work, plan, &mut machines, state, lock).await?;
    for (machine, target, routes, services) in reviewed {
        let id = &machine.id;
        let Some(connection) = machines.remove(id.name()) else { continue };
        let count = daemons.len();
        let deployed = async {
            let ready = server::initialized(machine, connection, state, lock).await?;
            let outcome = target.apply((id, ready), services, work, state, lock).await?;
            if let Some(worker) = routes.daemon(id, &state.record)? {
                daemons::install(&outcome.connection, id).await?;
                daemons.push(worker);
            }
            daemons::reconcile(&outcome.connection, document, named, id, &daemons, bound).await?;
            fingerprint.update(outcome.fingerprint);
            printed(Printed::Parts, outcome.report.as_bytes())?;
            Ok::<_, DeploymentError>(())
        }
        .await;
        daemons.truncate(count);
        if let Err(error) = deployed {
            recover(work).await;
            let interrupted = matches!(&error, DeploymentError::Store(fault) if !matches!(fault, StateError::Lost(_) | StateError::Misplaced { .. } | StateError::Ownership(_)));
            failures.push((id.name().clone(), error));
            if interrupted {
                break;
            }
        }
    }
    failures.sort_by(|(left, _), (right, _)| left.cmp(right));
    NEVec::try_from_vec(failures).map_or(Ok(()), |errors| Err(DeploymentError::Machines(errors)))?;
    let identity = DeploymentIdentity { revision, fingerprint: hex::encode(fingerprint.finalize()) };
    lock.applied(state, identity).await?;
    Ok(())
}

async fn recover(work: &mut machine::Work<'_>) {
    let Some(docker) = work.active.take() else { return };
    if let Err(errors) = zirbana_docker::recover_groups(&docker, work.project).await {
        errors.iter().for_each(|error| tracing::error!(%error, "service recovery failed"));
    }
    if let Err(error) = crate::application::recover(&docker, work.project, work.bound).await {
        tracing::error!(%error, "application recovery failed");
    }
}

// --- [COMPOSITION] ---------------------------------------------------------------------

mod daemons;
mod machine;
mod server;
