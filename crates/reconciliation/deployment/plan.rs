use core::iter;
use core::num::NonZero;
use std::collections::{BTreeMap, BTreeSet, HashMap};
use std::os::unix::process::CommandExt;

use futures::future::OptionFuture;
use futures::{StreamExt, stream};
use itertools::{Either, Itertools};
use jiff::Timestamp;
use nonempty_collections::{IntoNonEmptyIterator, NEVec, NonEmptyIterator};
use oci_spec::distribution::Reference;
use secrecy::SecretString;
use validated::Validated;
use zirbana_docker::{
    Daemon, Docker, DockerError, Guest, PartLifetime, Project, ProjectObservation, Reach, SessionHome, Steps, Wanted, accessed, configured, endpoint, observe_daemon, observe_guest, observe_project,
    planned, project, running, session_labels, wanted,
};
use zirbana_document::{Container, DockerStart, Document, Environment, Keep, LOCAL, Lifetime, Name, Os, Restart, SYSTEM, Scope, Source, Start, Subject, literal};
use zirbana_image::{Image, inspect_images, select_acquisitions};
use zirbana_plan::{EngineHome, OWN, Own, Resources, Subfolder, kept, resolved};
use zirbana_state::{Record, read_file};
use zirbana_supervisor::{Change, Endpoint, Install, Status, SupervisorError, changes, contents, filed, install, located, own};

use crate::apply::carried_guest;
use crate::host::{Host, Run, locked, printed, processors};
use crate::housekeeping::tended;
use crate::inventory::{inputs, inventory};
use crate::report::{Local, Plan};
use crate::services::{Operations, Services};
use crate::{DeploymentError, DriverError, Operation, Printed};

// --- [TYPES] ---------------------------------------------------------------------------

#[derive(Debug, Clone, Copy)]
pub(crate) enum Mode {
    Plan,
    Apply,
}

// --- [MODELS] --------------------------------------------------------------------------

#[derive(Debug, Clone)]
pub enum Target {
    Local,
    Named(Name),
}

impl Target {
    pub(crate) fn environment<'document>(&self, document: &'document Document) -> Result<Option<&'document Environment>, DeploymentError> {
        match self {
            Self::Local => Ok(None),
            Self::Named(name) => document.environment(name).map(Some).ok_or_else(|| {
                let held = document.environments.iter().map(|env| env.id.name().clone()).collect();
                DeploymentError::Absent { environment: name.clone(), held }
            }),
        }
    }
}

pub(crate) struct Deployment {
    pub plan: Plan,
    pub partial: bool,
    pub placement: zirbana_plan::Placement,
    pub held: zirbana_vendors::doppler::Secrets,
    pub machines: BTreeMap<Name, zirbana_ssh::Connection>,
}

// --- [OPERATIONS] ----------------------------------------------------------------------

pub(crate) fn local_resources(document: &Document) -> Result<Resources, DeploymentError> { resolved(document, SYSTEM).map_err(|refusals| DeploymentError::Refused { refusals, environment: None }) }

pub(crate) async fn local(document: &Document, host: &Host, resources: &Resources, bound: NonZero<usize>, mode: Mode) -> Result<(Local, Option<(Docker, Daemon)>), DeploymentError> {
    let home = &host.home;
    let needs = !resources.containers.is_empty() || !resources.instances.is_empty();
    let external = configured(SYSTEM, EngineHome::User(home))?.is_some();
    let (install, mut daemons, lock, guest) = match mode {
        Mode::Plan => {
            let (units, guest) = tokio::join!(local_daemons(document, host, resources, bound), needed(document, host, needs));
            match (units, guest) {
                (Ok((install, daemons)), Ok(guest)) => (install, daemons, None, guest),
                (Err(DeploymentError::Driver(mut errors)), Err(error)) => {
                    errors.push(error);
                    return Err(DeploymentError::Driver(errors));
                }
                (Err(error), _) => return Err(error),
                (_, Err(error)) => return Err(error.into()),
            }
        }
        Mode::Apply => {
            let (install, daemons) = local_daemons(document, host, resources, bound).await?;
            tended(home, bound).await;
            let lock = OptionFuture::from((!external && SYSTEM == Os::Macos).then(|| locked(kept(EngineHome::User(home), Own::GuestLock), fs_err::File::lock))).await.transpose()?;
            (install, daemons, lock, needed(document, host, needs).await?)
        }
    };
    let restarting = matches!(guest, Some(Guest::Made { running: true, edits: Some(_) }));
    let held = if restarting { observe_docker(EngineHome::User(home)).await? } else { None };
    let restarted = match &held {
        Some((docker, _)) => running(docker).await?,
        None => Vec::new(),
    };
    let opening = Local { guest, restarted, install, ..Local::default() };
    OptionFuture::from(matches!(mode, Mode::Apply).then(async || {
        printed(Printed::Plan, opening.to_string().as_bytes())?;
        carried_guest(document, host, opening.guest.as_ref()).await
    }))
    .await
    .transpose()?;
    drop(lock);
    let reach = external
        || match (SYSTEM, mode) {
            (Os::Linux, Mode::Plan | Mode::Apply) => true,
            (Os::Macos, Mode::Plan) => matches!(opening.guest, Some(Guest::Made { running: true, edits: _ })),
            (Os::Macos, Mode::Apply) => opening.guest.is_some(),
        };
    let reached = match (mode, held) {
        (Mode::Plan, Some(answered)) => Some(answered),
        (Mode::Apply, _) if reach && needs => docker(host).await?,
        (Mode::Plan | Mode::Apply, _) if reach => observe_docker(EngineHome::User(home)).await?,
        (Mode::Plan | Mode::Apply, _) => None,
    };
    daemons.extend(agent(host, document.local.docker.start).await?);
    Ok((Local { daemons, ..opening }, reached))
}

pub(crate) async fn local_daemons(document: &Document, host: &Host, resources: &Resources, bound: NonZero<usize>) -> Result<(Vec<Install>, Vec<Vec<Change>>), DeploymentError> {
    let environment = literal!(Name, LOCAL);
    let refused = |refusals| DeploymentError::Refused { refusals, environment: None };
    let stated = &resources.daemons;
    let found = zirbana_supervisor::found(Endpoint::Here(SYSTEM), host.path.to_str().unwrap_or_else(|| SYSTEM.default_path()), stated, bound).await?;
    let supervised = located(stated.clone(), &found, &Subject::Local).map_err(refused)?;
    let scheduled = resources.containers.iter().any(|container| matches!(container.lifetime, Lifetime::Expiring { .. })).then_some(Scope::User);
    let scopes = supervised.iter().map(|daemon| daemon.scope).chain(scheduled);
    let (install, proposed) = tokio::join!(install(&host.home, scopes), changes(&host.home, &document.backend, &environment, &supervised, bound));
    let daemons = match proposed {
        Ok(daemons) => Validated::Good(daemons),
        Err(errors) => match errors.first() {
            SupervisorError::Refused(refusals) => return Err(refused(refusals.clone())),
            _ => Validated::Fail(errors.into_nonempty_iter().map(DriverError::from).collect()),
        },
    };
    Ok(Validated::from(install.map_err(DriverError::from)).map2(daemons, |install, changes| (install, changes)).ok()?)
}

pub(crate) async fn placed(document: &Document, named: &Environment, host: &Host, bound: NonZero<usize>, deadline: Option<std::time::Instant>) -> Result<Deployment, DeploymentError> {
    let refused = |refusals| DeploymentError::Refused { refusals, environment: Some(named.id.name().clone()) };
    let mut placement = zirbana_plan::placed(document, named).map_err(refused)?;
    let (held, missing, native) = inputs(document, named, &placement, host).await;
    let accounts = zirbana_vendors::Accounts::new(&held.names, native);
    let running = placement.processes.iter().map(|run| &run.process.app).collect::<BTreeSet<_>>();
    let apps = document
        .apps
        .iter()
        .filter(|app| running.contains(&app.id))
        .filter_map(|app| match &app.source {
            Source::Image(zirbana_document::Image { reference }) => Some((app.id.name(), reference)),
            Source::Base(_) | Source::Files(_) => None,
        })
        .collect::<BTreeMap<_, _>>();
    let references = iter::chain(placement.resources.containers.iter().map(|container| &container.image), apps.values().copied());
    let (mut inventory, discovered, reached) = tokio::join!(
        inventory(document, named, &placement, &accounts, bound, missing),
        inspect_images(references, held.docker_auth_config.as_ref(), bound),
        crate::remote::access(document, named, host, &held, &accounts, &named.machines, bound)
    );
    let mut images = Vec::with_capacity(discovered.len());
    for (reference, answer) in discovered.into_iter().sorted_by_cached_key(|(reference, _)| reference.whole()) {
        match answer {
            Ok(observed) => {
                inventory.platforms.insert(reference.whole(), observed.architectures);
                images.push(observed.image);
            }
            Err(error) => inventory.failures.push(error.to_string()),
        }
    }
    let mut machines = BTreeMap::new();
    let (reached, state) = match reached {
        Ok((connections, state)) => (connections, Some(state)),
        Err(failure) => {
            inventory.failures.push(format!("environment state: {}", std::error::Report::new(failure)));
            (BTreeMap::new(), None)
        }
    };
    let observed = stream::iter(reached)
        .map(async |(name, machine)| {
            let result = async {
                let access = machine?;
                let facts = OptionFuture::from(access.connection.as_ref().map(crate::inventory::ssh::observe)).await.transpose()?;
                Ok::<_, DeploymentError>((access, facts))
            }
            .await;
            (name, result)
        })
        .buffered(bound.get())
        .collect::<Vec<_>>()
        .await;
    for (name, observed_host) in observed {
        match observed_host {
            Ok((access, facts)) => {
                if let Some(machine) = inventory.machines.get_mut(&name) {
                    machine.host = facts;
                    machine.provision = match (&access.instance, &access.connection) {
                        (None, None) => Some("create Droplet".to_owned()),
                        (Some(_), None) => Some("complete Droplet startup".to_owned()),
                        _ => None,
                    };
                    machine.server = access.instance;
                }
                if let Some(connection) = access.connection {
                    machines.insert(name, connection);
                }
            }
            Err(error) => inventory.failures.push(format!("{name}: {}", std::error::Report::new(error))),
        }
    }
    let apps = apps.into_iter().map(|(id, image)| (id, image.whole())).collect();
    inventory.assign(&mut placement, document, named, &apps, deadline).await;
    if let Some(state) = state {
        let project = project(&document.backend, named.id.name());
        inventory.rollout(&project, &placement, &named.postgres, &machines, &state, bound).await;
    }
    let partial = inventory.partial();
    Ok(Deployment { plan: Plan::named(document, named, &placement, &images, inventory), partial, placement, held, machines })
}

pub async fn plan(run: &mut Run, document: &Document, environment: &Target, json: bool, host: &Host) -> Result<(), DeploymentError> {
    let bound = processors()?;
    let (plan, partial) = match environment.environment(document)? {
        None => {
            let resources = local_resources(document)?;
            let (effects, observed) = run
                .bounded(async || {
                    let (mut effects, reached) = Box::pin(local(document, host, &resources, bound, Mode::Plan)).await?;
                    let project = project(&document.backend, &literal!(Name, LOCAL));
                    let services = Services::resolve(&project, &resources.instances, &document.local.postgres, bound).await?;
                    effects.services = services.names().cloned().collect();
                    let observed = match reached {
                        Some((docker, daemon)) => {
                            let mut observed = observe_project(&docker, &project, bound).await?;
                            let home = EngineHome::User(&host.home);
                            observed.local_session = Some(SessionHome::new(home)?);
                            let record = if resources.instances.is_empty() {
                                Record::default()
                            } else {
                                let store = kept(home, Own::In(Subfolder::Store));
                                services.credentials(read_file(&store, &document.backend).await?.place(&resources.instances)?, &observed)?
                            };
                            let missing = services.ports().any(|(name, port)| record.instances.get(name).is_none_or(|instance| !instance.ports.contains_key(&port)));
                            let (images, steps) = if missing {
                                effects.deferred_services = true;
                                observed.retaining = true;
                                let (images, steps) = steps(&project, &resources.containers, &[], &observed, (host, &docker, &daemon), PartLifetime::Durable, bound).await?;
                                (select_acquisitions(&steps, &images), steps)
                            } else {
                                let Operations { images, steps, .. } = services.changes(&record, host, (&docker, &daemon), &resources.containers, observed.clone(), PartLifetime::Durable).await?;
                                (images, steps)
                            };
                            effects.acquisitions = images;
                            effects.containers = Some(steps);
                            Some(observed)
                        }
                        None => {
                            effects.deferred_services = !effects.services.is_empty();
                            if resources.containers.is_empty() && resources.instances.is_empty() {
                                effects.containers = Some(Steps::default());
                            }
                            None
                        }
                    };
                    Ok::<_, DeploymentError>((effects, observed))
                })
                .await?;
            (Plan::local(document, &resources, &effects, observed.as_ref()), false)
        }
        Some(named) => {
            let deadline = run.deadline();
            let Deployment { plan, partial, .. } = run.bounded(async || Box::pin(placed(document, named, host, bound, deadline)).await).await?;
            (plan, partial)
        }
    };
    let text = if json { format!("{}\n", serde_json::to_string(&plan)?) } else { plan.to_string() };
    printed(Printed::Plan, text.as_bytes())?;
    if partial { Err(DeploymentError::PartialPlan) } else { Ok(()) }
}

pub(crate) async fn needed(document: &Document, host: &Host, needs: bool) -> Result<Option<Guest>, DriverError> {
    match SYSTEM {
        Os::Macos if configured(SYSTEM, EngineHome::User(&host.home))?.is_none() => {
            let home = fs_err::tokio::canonicalize(&host.home).await?;
            let listed = observe_guest(&host.home, &host.path).await?;
            Ok(zirbana_docker::guest(&document.local.docker, &home, listed.as_deref(), needs)?)
        }
        Os::Linux | Os::Macos => Ok(None),
    }
}

pub(crate) async fn docker(host: &Host) -> Result<Option<(Docker, Daemon)>, DeploymentError> {
    let home = EngineHome::User(&host.home);
    let access = match SYSTEM {
        Os::Linux if configured(SYSTEM, home)?.is_none() => accessed(&host.home, &endpoint(SYSTEM, home)).await,
        Os::Linux | Os::Macos => Ok(None),
    };
    let granted = match access.map(Some) {
        Err(DockerError::Stopped { socket: _ }) => Ok(None),
        other => other,
    }?;
    match granted {
        None => Ok(None),
        Some(Some(mut again)) => Err(DeploymentError::Io { operation: Operation::Regroup, source: again.env(crate::host::STARTED, host.started.to_string()).exec() }),
        Some(None) => observe_docker(home).await,
    }
}

async fn observe_docker(home: EngineHome<'_>) -> Result<Option<(Docker, Daemon)>, DeploymentError> {
    match zirbana_docker::local(SYSTEM, home).await? {
        None => Ok(None),
        Some(docker) => {
            let daemon = observe_daemon(&docker).await?;
            Ok(Some((docker, daemon)))
        }
    }
}

pub(crate) async fn steps(
    project: &Project,
    containers: &[Container<Keep<Start, Restart, NonZero<u16>>>],
    parts: &[NEVec<Wanted>],
    observed: &ProjectObservation,
    (host, docker, daemon): (&Host, &Docker, &Daemon),
    lifetime: PartLifetime<'_>,
    bound: NonZero<usize>,
) -> Result<(Vec<Image>, Steps), DeploymentError> {
    let ProjectObservation { containers: held, .. } = observed;
    let expiring =
        containers.iter().filter(|container| matches!(container.lifetime, Lifetime::Expiring { .. })).map(|container| zirbana_docker::name(project, container.id.name())).collect::<BTreeSet<_>>();
    let ids = held.iter().filter(|container| container.name.as_deref().is_some_and(|name| expiring.contains(name.trim_start_matches('/')))).filter_map(|container| container.id.as_deref());
    let records = match docker.reach() {
        Reach::Machine(connection) => {
            let files = ids.map(|id| (kept(EngineHome::System, Own::Deadline { id }), id)).collect::<BTreeMap<_, _>>();
            let read = contents(Endpoint::Machine(connection), files.keys().map(std::path::PathBuf::as_path)).await?;
            files
                .into_iter()
                .filter_map(|(file, id)| read.get(&file).map(|bytes| zirbana_document::read(bytes).map(|record| (id.to_owned(), record)).map_err(|source| DockerError::Unread { file, source })))
                .collect::<Result<BTreeMap<_, _>, _>>()?
        }
        Reach::Socket(_) | Reach::Guest { .. } => {
            let (records, unread): (Vec<_>, Vec<_>) = stream::iter(ids)
                .map(async |id| zirbana_docker::held(&kept(EngineHome::User(&host.home), Own::Deadline { id })).await.map(|stored| stored.map(|record| (id.to_owned(), record))))
                .buffer_unordered(bound.get())
                .collect::<Vec<_>>()
                .await
                .into_iter()
                .partition_result();
            NEVec::try_from_vec(unread).map_or(Ok(records), Err)?.into_iter().flatten().collect()
        }
    };
    let answered = pulls(containers.iter().map(|container| &container.image), host.auth_config.as_ref(), bound).await?;
    let now = Timestamp::now();
    let session = lifetime.session().map(|home| session_labels(home, &project.to_string())).transpose()?;
    #[expect(clippy::indexing_slicing, reason = "`pulls` answers an image of every reference it reads, and it read each container's")]
    let wanted = containers
        .iter()
        .map(|container| {
            let mut row = wanted(project, container, daemon.gateway, &answered[&container.image].selector(), now, held, &records)?;
            let marks = session.as_ref().filter(|_| matches!(container.lifetime, Lifetime::Ephemeral));
            row.body.labels.get_or_insert_default().extend(marks.into_iter().flat_map(Clone::clone));
            Ok::<_, DockerError>(row)
        })
        .collect::<Result<Vec<_>, _>>()?;
    let steps = planned(project, &wanted, parts, observed)?;
    Ok((answered.into_values().collect(), steps))
}

pub(crate) async fn pulls<'read, I>(references: I, held: Option<&SecretString>, bound: NonZero<usize>) -> Result<HashMap<&'read Reference, Image>, DeploymentError>
where I: IntoIterator<Item = &'read Reference> {
    let (images, failures) =
        inspect_images(references, held, bound).await.into_iter().sorted_by_cached_key(|(reference, _)| reference.whole()).partition_map::<HashMap<_, _>, Vec<_>, _, _, _>(|(reference, result)| {
            match result {
                Ok(found) => Either::Left((reference, found.image)),
                Err(error) => Either::Right(error),
            }
        });
    NEVec::try_from_vec(failures).map_or(Ok(images), |errors| Err(errors.into()))
}

pub(crate) async fn agent(host: &Host, start: Option<DockerStart>) -> Result<Vec<Vec<Change>>, DeploymentError> {
    match SYSTEM {
        Os::Macos if configured(SYSTEM, EngineHome::User(&host.home))?.is_none() => {
            let home = &host.home;
            let daemon = zirbana_docker::agent(home)?;
            let name = own(daemon.id.name().as_ref());
            let held = contents(Endpoint::Here(SYSTEM), [filed(SYSTEM, EngineHome::User(home), &name, daemon.keep.start).as_path()]).await?;
            let shown = zirbana_supervisor::read_status(Endpoint::Here(SYSTEM), Scope::User, &name).await?;
            let loaded = match shown.status {
                Status::Unloaded => BTreeMap::new(),
                Status::Running { pid: _ } | Status::Exited { code: _ } | Status::Signalled { signal: _ } => BTreeMap::from([((name, Scope::User), shown)]),
            };
            let wanted = matches!(start, Some(DockerStart::Login)).then_some(daemon);
            let observed = zirbana_supervisor::Observed { held, loaded, ..Default::default() };
            Ok(zirbana_supervisor::planned(SYSTEM, OWN, home, wanted.as_slice(), &observed, &Subject::Local)?)
        }
        Os::Linux | Os::Macos => Ok(Vec::new()),
    }
}
