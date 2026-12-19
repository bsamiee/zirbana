use core::cell::OnceCell;
use core::iter;
use core::num::{NonZero, ParseIntError};
use std::collections::{BTreeMap, BTreeSet};
use std::path::{Path, PathBuf};
use std::{io, process, slice};

use futures::future::{self, OptionFuture};
use itertools::Itertools;
use nonempty_collections::NEVec;
use rand::rand_core::UnwrapErr;
use rand::rngs::SysRng;
use secrecy::SecretString;
use zirbana_docker::{
    Change, Docker, DockerError, Formed, PartLifetime, Project, ProjectObservation, SessionHome, belongs, changed, clear_network, inspect_container, name, observe_daemon, parts, unit,
};
use zirbana_document::postgres::{EngineRole, Installation, PASSWORD, POOLER, engine_role};
use zirbana_document::{Category, FIXTURE, FixtureInstance, FixtureParams, Generated, Label, Name, Owner, Property, Request, ServiceMode, form, instance, interface, literal, ports};
use zirbana_image::{Image, select_acquisitions};
use zirbana_plan::{Connection, EngineHome, Own, kept, outputs};
use zirbana_shares::postgres::{Declaration, FIXTURE_REPLICAS, Fixture, Template, fixed, numbered, read, template, templated};
use zirbana_shares::{Procedure, Wanted};
use zirbana_state::{CredentialKind, CredentialRequest, Record, ShareCredentials, StateError, assign_ports, draw, draw_credentials, draw_secrets};

use crate::DeploymentError;
use crate::host::locked;
use crate::services::{Operations, apply_with_ports};
use crate::shares::{apply_shares, held, plan_shares};

// --- [MODELS] --------------------------------------------------------------------------

#[derive(Debug)]
pub struct FixtureLease {
    copy: String,
    instance: Name,
    server: zirbana_state::Instance,
    own: Option<Project>,
}

// --- [OPERATIONS] ----------------------------------------------------------------------

async fn cleared(docker: &Docker, project: &Project) -> Result<(), NEVec<DockerError>> {
    let containers = docker.project_containers(project).await.map_err(DockerError::from)?;
    let removals = future::join_all(containers.into_iter().map(async |container| {
        let name = container.names.into_iter().flatten().next().map_or_else(|| project.to_string(), |name| name.trim_start_matches('/').to_owned());
        let id = container.id.ok_or_else(|| DockerError::Unanswered { subject: name.clone() })?;
        Box::pin(changed(docker, Change::Remove { name, id })).await
    }))
    .await;
    NEVec::try_from_vec(removals.into_iter().filter_map(Result::err).flatten().collect()).map_or(Ok(()), Err)?;
    Ok(clear_network(docker, project).await?)
}

pub async fn start_fixture(
    docker: &Docker,
    home: &Path,
    label: &Label,
    handle: u64,
    root: &OnceCell<PathBuf>,
    asked: &FixtureParams,
    bound: NonZero<usize>,
) -> Result<(FixtureLease, Vec<(Property, SecretString)>), DeploymentError> {
    let postgres = match &asked.request {
        Request::Postgres(postgres) => Ok(postgres),
        other @ (Request::Bucket(_) | Request::Cache | Request::Kv | Request::Stream(_) | Request::Identity(_) | Request::Queue(_) | Request::Receive(_)) =>
            Err(DeploymentError::Unfixed { category: Category::from(other) }),
    }?;
    let (category, member) = interface(Category::RelationalDatabase).instance;
    let (instance, machined) = (instance(category), form(category, member).ok_or(DeploymentError::Formless { category, member })?);
    let unrecorded = || DeploymentError::from(zirbana_plan::PlanError::Unrecorded { instance: instance.clone() });
    let folder = match (&postgres.structure, root.get()) {
        (None, _) => None,
        (Some(structure), Some(held)) => Some(held.join(&*structure.folder)),
        (Some(structure), None) => {
            let engine_home = home.to_owned();
            let walked = tokio::task::spawn_blocking(move || -> io::Result<PathBuf> {
                let working = fs_err::canonicalize(".")?;
                let entries = working.ancestors().map(|ancestor| (ancestor, kept(EngineHome::User(&engine_home), Own::Root { root: ancestor })));
                let mut recorded = entries.map(|(ancestor, entry)| Ok::<_, io::Error>(fs_err::exists(entry)?.then_some(ancestor)));
                Ok(match recorded.find_map(Result::transpose).transpose()? {
                    Some(deepest) => deepest.to_owned(),
                    None => working,
                })
            })
            .await
            .map_err(io::Error::from)??;
            Some(root.get_or_init(|| walked).join(&*structure.folder))
        }
    };
    let files = OptionFuture::from(folder.as_deref().map(read)).await.transpose()?;
    let named = template(&serde_jcs::to_vec(&asked.request)?, files.as_ref());
    let engine = EngineHome::User(home);
    let installation = Installation::requested([(named.as_str(), &postgres.extensions)]).map_err(|reason| DeploymentError::Unsupported { target: instance.clone(), reason })?;
    let dedicated = matches!(asked.instance, FixtureInstance::Own) || installation.dedicated();
    let scope = match dedicated {
        true => Some(format!("{}.{handle}", process::id())),
        false if installation != Installation::default() => Some(template(&serde_jcs::to_vec(&installation)?, None)),
        false => None,
    };
    let project = Project::Fixture { label: label.clone(), home: Some(SessionHome::new(engine)?), scope };
    let lock = OptionFuture::from((!dedicated).then(|| locked(kept(engine, Own::FixtureLock { instance: &name(&project, &instance) }), fs_err::File::lock))).await.transpose()?;
    let pooler = unit(&project, &instance, Some(POOLER)).map_err(|error| DockerError::Refused(NEVec::new(error)))?;
    let called = [name(&project, &instance), pooler];
    let (inspections, failures): (Vec<_>, Vec<_>) = future::join_all(called.iter().map(|container| inspect_container(docker, container))).await.into_iter().partition_result();
    NEVec::try_from_vec(failures).map_or(Ok(()), Err)?;
    let running = inspections.into_iter().map(|held| {
        held.filter(|container| {
            belongs(container.config.as_ref().and_then(|config| config.labels.as_ref()), &project)
                && container.state.as_ref().is_some_and(|state| state.running == Some(true) && state.restarting != Some(true) && state.paused != Some(true))
        })
    });
    let found = running
        .collect::<Option<Vec<_>>>()
        .map(|running| {
            let unexposed = || DeploymentError::Unexposed { instance: instance.clone(), secret: Generated::Password };
            let mut env = running.iter().flat_map(|container| container.config.iter().flat_map(|config| config.env.iter().flatten()));
            let password = env.find_map(|pair| pair.strip_prefix(PASSWORD)?.strip_prefix('=')).ok_or_else(unexposed)?;
            let bindings =
                iter::zip(&called, &running).flat_map(|(name, container)| container.host_config.iter().flat_map(|host| host.port_bindings.iter().flatten()).map(move |binding| (name, binding)));
            let published = bindings.filter_map(|(name, (exposed, mapped))| Some((name, exposed.strip_suffix("/tcp")?, mapped.iter().flatten().find_map(|binding| binding.host_port.as_deref())?)));
            let ports = published.map(|(name, exposed, host)| {
                let unported = |source: ParseIntError| DockerError::Ported { container: name.clone(), source };
                Ok::<_, DockerError>((exposed.parse().map_err(unported)?, host.parse().map_err(unported)?))
            });
            let ports = ports.collect::<Result<BTreeMap<_, _>, _>>()?;
            Ok::<_, DeploymentError>(zirbana_state::Instance { secrets: BTreeMap::from([(Generated::Password, SecretString::from(password))]), ports, ..zirbana_state::Instance::default() })
        })
        .transpose()?;
    let made = async || -> Result<zirbana_state::Instance, DeploymentError> {
        let daemon = observe_daemon(docker).await?;
        let wanted = [CredentialRequest { instance: instance.clone(), volume: None, secrets: machined.secrets() }];
        let fresh = draw_secrets(Record::default(), &wanted, &BTreeSet::new(), UnwrapErr(SysRng)).map_err(StateError::Lost)?;
        let pinned = Image::resolve(installation.image());
        let mut record = apply_with_ports(docker, &daemon, slice::from_ref(&instance), bound, fresh, async |client, observed_daemon, refusing: &BTreeSet<NonZero<u16>>, previous| {
            Box::pin(cleared(client, &project)).await?;
            let (record, _) = assign_ports(previous, ports(member).iter().map(|&port| (&instance, port)), &BTreeSet::new(), refusing)?;
            let stored = record.instances.get(&instance).ok_or_else(unrecorded)?;
            let mut services = machined.services(&instance, ServiceMode::Fixture, &stored.secrets).map_err(|secrets| DeploymentError::Undrawn { instance: instance.clone(), secrets })?;
            installation.configure(services.first_mut(), &BTreeMap::new()).map_err(|reason| DeploymentError::Unsupported { target: instance.clone(), reason })?;
            let held = vec![Formed { instance: instance.clone(), image: pinned.selector(), category, member, services, ports: &stored.ports }];
            let (flags, upload) = zirbana_shares::traefik::fronted(&zirbana_docker::fronts(&held)?)?;
            let staged = parts(&project, held, &[], observed_daemon, &flags, &upload, PartLifetime::Session(engine))?;
            let steps = zirbana_docker::planned(&project, &[], &staged, &ProjectObservation::default())?;
            Ok((record, Operations { images: select_acquisitions(&steps, [&pinned]), steps, reloads: Vec::new(), volumes: Vec::new() }))
        })
        .await?;
        record.instances.remove(&instance).ok_or_else(unrecorded)
    };
    let server = match found {
        Some(server) => server,
        None => Box::pin(made()).await?,
    };
    let template_state = OptionFuture::from((!dedicated).then(async || templated(&held(&instance, &server), &named).await)).await.transpose()?;
    let unmade = match template_state.unwrap_or(Template::Absent) {
        Template::Marked => false,
        Template::Unmarked => {
            fixed(&held(&instance, &server), Fixture::Unmade { database: &named }).await?;
            true
        }
        Template::Absent => true,
    };
    let ready = OptionFuture::from(unmade.then(async || {
        let owner = Owner::Backend { name: literal!(Name, FIXTURE) };
        let roles = [named.clone(), engine_role(&named, EngineRole::Reader)];
        let migrator = files.as_ref().map(|_| engine_role(&named, EngineRole::Migrator));
        let logins = roles.iter().chain(migrator.iter()).map(|role| (role.as_str(), CredentialKind::Login));
        let record = draw_credentials(Record { instances: BTreeMap::from([(instance.clone(), server.clone())]) }, &instance, logins, UnwrapErr(SysRng));
        let stored = record.instances.get(&instance).ok_or_else(unrecorded)?;
        let share = Wanted {
            owner: &owner,
            spelling: &named,
            extensions: &postgres.extensions,
            settings: &postgres.settings,
            folder: files.as_ref().map(|files| Declaration { files, allow: postgres.structure.as_ref().map_or(&[], |structure| structure.allow.as_slice()) }),
            replicas: FIXTURE_REPLICAS,
            work: &[],
            sender_replicas: &BTreeMap::new(),
            bucket: None,
        };
        apply_shares(docker, &project, &instance, stored, &plan_shares(&Procedure::Postgres, docker, &project, &instance, stored, &[share], bound).await?).await?;
        if dedicated {
            let login = |role: &String| match stored.shares.get(role) {
                Some(ShareCredentials::Login { password } | ShareCredentials::Migrated { password, .. }) => Ok(password),
                _ => Err(unrecorded()),
            };
            let values = outputs(Connection::Database { spelling: &named, password: login(&roles[0])?, reader: login(&roles[1])? }, &instance, member, &server.ports)?;
            Ok::<_, DeploymentError>(Some(values))
        } else {
            fixed(&held(&instance, &server), Fixture::Template { database: &named }).await.map(|()| None).map_err(DeploymentError::from)
        }
    }))
    .await
    .transpose()?
    .flatten();
    drop(lock);
    if let Some(values) = ready {
        return Ok((FixtureLease { copy: named, instance, server, own: Some(project) }, values));
    }
    let (copy, password) = (format!("{named}_{}", numbered(&held(&instance, &server)).await?), draw(Generated::Password, &mut UnwrapErr(SysRng)));
    let reader = draw(Generated::Password, &mut UnwrapErr(SysRng));
    fixed(&held(&instance, &server), Fixture::Copy { settings: &postgres.settings, database: &copy, template: &named, password: &password, reader: &reader }).await?;
    let values = outputs(Connection::Database { spelling: &copy, password: &password, reader: &reader }, &instance, member, &server.ports)?;
    Ok((FixtureLease { copy, instance, server, own: None }, values))
}

pub async fn release_fixture(docker: &Docker, FixtureLease { copy, instance, server, own }: FixtureLease) -> Result<(), DeploymentError> {
    match own {
        None => Ok(fixed(&held(&instance, &server), Fixture::Drop { database: &copy }).await?),
        Some(project) => Ok(Box::pin(cleared(docker, &project)).await?),
    }
}
