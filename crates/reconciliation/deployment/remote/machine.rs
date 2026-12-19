use core::num::NonZero;
use std::collections::{BTreeMap, BTreeSet};

use futures::{StreamExt, stream};
use itertools::Itertools;
use nonempty_collections::NEVec;
use secrecy::SecretString;
use zirbana_docker::{Daemon, Docker, DockerError, Label, PartLifetime, Project, dialed, labelled, observe_daemon, observe_project};
use zirbana_document::{Category, Container, Document, Environment, Id, Keep, Kind, Lifetime, Restart, Setting, Start, VariableName, app_secret};
use zirbana_plan::{Access, Instance, PlanError, Run, connected};
use zirbana_ssh::{Connection, SshError};
use zirbana_state::{EnvironmentLock, EnvironmentState, Record};

use crate::application::deployed;
use crate::services::{Services, apply_with_ports, serving};
use crate::{DeploymentError, DriverError, Host};

// --- [MODELS] --------------------------------------------------------------------------

pub(super) struct Work<'deployment> {
    pub project: &'deployment Project,
    pub document: &'deployment Document,
    pub environment: &'deployment Environment,
    pub host: &'deployment Host,
    pub runs: &'deployment [Run],
    pub bound: NonZero<usize>,
    pub secrets: &'deployment BTreeMap<String, SecretString>,
    pub active: Option<Docker>,
}

pub(super) struct Outcome {
    pub connection: Connection,
    pub fingerprint: Vec<u8>,
    pub report: String,
}

// --- [SERVICES] ------------------------------------------------------------------------

#[derive(Default)]
pub(super) struct Target {
    pub instances: Vec<Instance>,
    pub containers: Vec<Container<Keep<Start, Restart, NonZero<u16>>>>,
}

impl Target {
    pub(super) async fn apply(
        &self,
        (id, connection): (&Id<{ Kind::Machine }>, Connection),
        services: Services<'_>,
        work: &mut Work<'_>,
        state: &mut EnvironmentState,
        lock: &mut EnvironmentLock<'_>,
    ) -> Result<Outcome, DeploymentError> {
        let Self { instances, containers } = self;
        let Work { project, document, environment, host, runs, bound, secrets, active: _ } = *work;
        let parts = services.names().cloned().collect::<Vec<_>>();
        let (reached, docker, daemon) = engine(connection).await?;
        work.active = Some(docker.clone());
        zirbana_docker::recover_groups(&docker, project).await?;
        if containers.iter().any(|unit| matches!(unit.lifetime, Lifetime::Expiring { .. })) {
            super::daemons::install(&reached, id).await?;
        }
        state.volumes.extend(services.volumes().map(|volume| (volume.clone(), id.name().clone())));
        let preserved = state.record.clone();
        let drawing = async |engine: &Docker, machine: &Daemon, refused: &BTreeSet<NonZero<u16>>, previous: Record| {
            let mut reservations = Vec::new();
            let prepared = async {
                let observed = observe_project(engine, project, bound).await?;
                let mut record = services.credentials(previous, &observed)?;
                for (name, port) in services.ports() {
                    let instance = record.instances.entry(name.clone()).or_default();
                    if instance.ports.get(&port).is_none_or(|held| refused.contains(held)) {
                        let reserved = reached.reserve().await?;
                        instance.ports.insert(port, reserved.port());
                        reservations.push(reserved);
                    }
                }
                state.record = record.clone();
                lock.save(state).await?;
                let changes = services.changes(&record, host, (engine, machine), containers, observed, PartLifetime::Durable).await?;
                Ok((record, changes))
            }
            .await;
            after_close(prepared, reservations.into_iter().map(zirbana_ssh::Forward::close), bound).await
        };
        state.record = apply_with_ports(&docker, &daemon, &parts, bound, preserved, drawing).await?;
        lock.save(state).await?;
        let mut tunnels = Vec::new();
        let reconciled = async {
            let mut managed = Record::default();
            for name in &parts {
                let mut stored = state.record.instances.get(name).cloned().ok_or_else(|| PlanError::Unrecorded { instance: name.clone() })?;
                for published in stored.ports.values_mut() {
                    let tunnel = reached.listen(*published).await?;
                    let local = NonZero::new(tunnel.address().port()).ok_or_else(|| std::io::Error::from(std::io::ErrorKind::AddrNotAvailable))?;
                    *published = local;
                    tunnels.push(tunnel);
                }
                managed.instances.insert(name.clone(), stored);
            }
            services.reconcile(&docker, &managed).await
        }
        .await;
        after_close(reconciled, tunnels.into_iter().map(zirbana_ssh::LocalForward::close), bound).await?;
        let assigned = runs.iter().filter(|run| run.on.iter().any(|(machine, _)| machine == id)).map(|run| &run.process.app).collect::<BTreeSet<_>>();
        let serving = serving(&state.record);
        let proxy = instances.iter().find(|instance| instance.category == Category::ReverseProxy).map(Instance::name);
        let values = document
            .apps
            .iter()
            .filter(|app| assigned.contains(&app.id))
            .map(|app| {
                let bindings = connected(app, instances, &serving, Access::Bridge { proxy })?;
                let settings = app
                    .settings
                    .iter()
                    .filter(|(_, setting)| matches!(setting, Setting::Secret))
                    .filter_map(|(key, _)| Some((VariableName::from(key), secrets.get(app_secret(&app.id, key).as_ref())?.clone())));
                Ok::<_, DeploymentError>((app.id.clone(), bindings.into_iter().chain(settings).collect()))
            })
            .collect::<Result<BTreeMap<_, _>, _>>()?;
        let deployed_engine = &docker;
        let launched = deployed((deployed_engine, &daemon, project), host, document, environment, (id, runs), &values, bound).await?;
        let running = observe_project(deployed_engine, project, bound).await?;
        work.active = None;
        let artifacts = running
            .containers
            .into_iter()
            .filter_map(|held| {
                let labels = held.config.as_ref()?.labels.as_ref();
                let hash = labelled(labels, Label::ConfigHash).map(str::to_owned);
                Some((held.name?, (held.image, hash)))
            })
            .collect::<BTreeMap<_, _>>();
        let fingerprint = serde_json::to_vec(&(id.name(), artifacts, services.structures()))?;
        let remote_host = reached.host();
        let service = parts.iter().flat_map(|name| {
            let bindings = state.record.instances.get(name).into_iter().flat_map(|stored| &stored.ports);
            bindings.map(move |(port, published)| format!("{id} {name} port {port} at 127.0.0.1:{published} on {remote_host}"))
        });
        let applications = launched.iter().map(|answer| {
            let at = answer.endpoint().map_or(String::new(), |_| format!(" on {remote_host}"));
            format!("{id} {answer}{at}")
        });
        let report = service.chain(applications).format_with("", |line, out| out(&format_args!("{line}\n"))).to_string();
        Ok(Outcome { connection: reached, fingerprint, report })
    }
}

// --- [OPERATIONS] ----------------------------------------------------------------------

async fn engine(connection: Connection) -> Result<(Connection, Docker, Daemon), DeploymentError> {
    let docker = dialed(&connection)?;
    match observe_daemon(&docker).await {
        Ok(daemon) => Ok((connection, docker, daemon)),
        Err(error) => {
            let held = zirbana_machine::read(&connection).await?;
            let steps = zirbana_machine::plan(&held);
            if steps.is_empty() {
                return Err(error.into());
            }
            let installed = zirbana_machine::converge(connection, &steps).await.map_err(NEVec::new)?;
            let provisioned = dialed(&installed)?;
            let daemon = observe_daemon(&provisioned).await?;
            Ok((installed, provisioned, daemon))
        }
    }
}

async fn after_close<T>(result: Result<T, DeploymentError>, releases: impl IntoIterator<Item = impl Future<Output = Result<(), SshError>>>, bound: NonZero<usize>) -> Result<T, DeploymentError> {
    let failed = stream::iter(releases).buffered(bound.get()).filter_map(async |answer| answer.err().map(DockerError::from).map(DriverError::from)).collect::<Vec<_>>().await;
    match (result, NEVec::try_from_vec(failed)) {
        (Ok(value), None) => Ok(value),
        (Ok(_), Some(errors)) => Err(DeploymentError::Driver(errors)),
        (Err(error), closed) => {
            closed.into_iter().flatten().for_each(|failure| tracing::error!(%failure, "could not close a machine's SSH forward"));
            Err(error)
        }
    }
}
