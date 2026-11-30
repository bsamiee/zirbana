use core::cell::OnceCell;
use core::iter;
use core::num::{NonZero, ParseIntError};
use std::collections::{BTreeMap, BTreeSet};
use std::path::{Path, PathBuf};
use std::{io, process, slice};

use futures::future::{self, OptionFuture};
use itertools::Itertools as _;
use nonempty_collections::NEVec;
use rand::distr::{Alphanumeric, SampleString as _};
use rand::rand_core::UnwrapErr;
use rand::rngs::SysRng;
use secrecy::SecretString;
use zirbana_docker::{Change, Docker, DockerError, Formed, Project, ProjectObservation, changed, containers, inspect_container, network, observe_daemon, parts};
use zirbana_document::{Category, FIXTURE, FixtureInstance, FixtureParams, Generated, Label, Name, Owner, Property, Request, ServiceMode, form, instance, interface, literal, ports};
use zirbana_image::{Image, select_acquisitions};
use zirbana_plan::{Connection, EngineHome, Front, Own, kept, outputs};
use zirbana_shares::postgres::{FIXTURE_REPLICAS, Fixture, Template, fixed, numbered, read, template, templated};
use zirbana_shares::{Procedure, Wanted};
use zirbana_state::{CredentialKind, CredentialRequest, Record, StateError, assign_ports, draw_credentials, draw_secrets};

use crate::DeploymentError;
use crate::host::locked;
use crate::shares::{apply_shares, held, plan_shares};
use crate::up::redrawn;

// --- [MODELS] --------------------------------------------------------------------------

#[derive(Debug)]
pub struct FixtureLease {
    copy: String,
    instance: Name,
    server: zirbana_state::Instance,
    own: Option<(Project, NEVec<String>)>,
}

// --- [OPERATIONS] ----------------------------------------------------------------------

async fn cleared(docker: &Docker, project: &Project, names: &NEVec<String>) -> Result<(), NEVec<DockerError>> {
    let removals = future::join_all(names.iter().map(|container| Box::pin(changed(docker, Change::Remove { name: container.clone() })))).await;
    NEVec::try_from_vec(removals.into_iter().filter_map(Result::err).flatten().collect()).map_or(Ok(()), Err)?;
    Box::pin(changed(docker, Change::RemoveNetwork { name: network(project).name })).await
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
    let unfixed = |category| Err(DeploymentError::Unfixed { category });
    let postgres = match &asked.request {
        Request::Postgres(postgres) => postgres,
        Request::Bucket(_) => return unfixed(Category::ObjectStorage),
        Request::Cache => return unfixed(Category::Cache),
        Request::Kv => return unfixed(Category::KeyValue),
        Request::Stream(_) => return unfixed(Category::Stream),
        Request::Identity(_) => return unfixed(Category::Identity),
        Request::Queue(_) | Request::Receive(_) => return unfixed(Category::Queue),
    };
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
                let mut recorded = entries.map(|(ancestor, entry)| fs_err::exists(entry).map(|held| held.then_some(ancestor)));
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
    let (project, lock) = match asked.instance {
        FixtureInstance::Shared =>
            (Project::Fixture { label: label.clone(), own: None }, Some(locked(kept(EngineHome::User(home), Own::FixtureLock { instance: instance.as_ref() }), fs_err::File::lock).await?)),
        FixtureInstance::Own => (Project::Fixture { label: label.clone(), own: Some((process::id(), handle)) }, None),
    };
    let wanted = [CredentialRequest { instance: instance.clone(), volume: None, secrets: machined.secrets() }];
    let fresh = draw_secrets(&Record::default(), &wanted, &BTreeSet::new(), UnwrapErr(SysRng)).map_err(StateError::Lost)?;
    let undrawn = |secrets| DeploymentError::Undrawn { instance: instance.clone(), secrets };
    let sample = machined.services(&instance, ServiceMode::Fixture, &fresh.instances.get(&instance).ok_or_else(unrecorded)?.secrets).map_err(undrawn)?;
    let called = containers(&project, &instance, &sample)?;
    let found = async || -> Result<Option<zirbana_state::Instance>, DeploymentError> {
        let (inspections, failures): (Vec<_>, Vec<_>) = future::join_all(called.iter().map(|container| inspect_container(docker, container))).await.into_iter().partition_result();
        NEVec::try_from_vec(failures).map_or(Ok(()), Err)?;
        let running = inspections.into_iter().map(|held| held.filter(|container| container.state.as_ref().is_some_and(|state| state.running == Some(true))));
        let Some(running) = running.collect::<Option<Vec<_>>>() else { return Ok(None) };
        let unexposed = || DeploymentError::Unexposed { instance: instance.clone(), secret: Generated::Password };
        let (variable, _) = sample.first().env.get(&Generated::Password).ok_or_else(unexposed)?;
        let mut env = running.iter().flat_map(|container| container.config.iter().flat_map(|config| config.env.iter().flatten()));
        let password = env.find_map(|pair| pair.strip_prefix(variable)?.strip_prefix('=')).ok_or_else(unexposed)?;
        let bindings = iter::zip(&called, &running).flat_map(|(name, container)| container.host_config.iter().flat_map(|host| host.port_bindings.iter().flatten()).map(move |binding| (name, binding)));
        let published = bindings.filter_map(|(name, (exposed, mapped))| Some((name, exposed.strip_suffix("/tcp")?, mapped.iter().flatten().find_map(|binding| binding.host_port.as_deref())?)));
        let ports = published.map(|(name, exposed, host)| {
            let unported = |source: ParseIntError| DockerError::Ported { container: name.clone(), source };
            Ok::<_, DockerError>((exposed.parse().map_err(unported)?, host.parse().map_err(unported)?))
        });
        let ports = ports.collect::<Result<BTreeMap<_, _>, _>>()?;
        Ok(Some(zirbana_state::Instance { secrets: BTreeMap::from([(Generated::Password, SecretString::from(password))]), ports, shares: BTreeMap::new() }))
    };
    let made = async || -> Result<zirbana_state::Instance, DeploymentError> {
        let daemon = observe_daemon(docker).await?;
        let pinned = Image::resolve(member, &daemon)?;
        let mut record = redrawn(docker, slice::from_ref(&instance), bound, async |refusing: &BTreeSet<NonZero<u16>>| {
            Box::pin(cleared(docker, &project, &called)).await?;
            let (record, _) = assign_ports(&fresh, ports(member).iter().map(|port| (&instance, *port)), &BTreeSet::new(), refusing)?;
            let stored = record.instances.get(&instance).ok_or_else(unrecorded)?;
            let formed = machined.services(&instance, ServiceMode::Fixture, &stored.secrets).map_err(undrawn)?;
            let held = vec![Formed { instance: instance.clone(), image: pinned.selector(), category, member, services: formed, ports: &stored.ports }];
            let fronts = zirbana_docker::fronts(&held)?;
            let fronting = fronts.iter().map(|(name, port)| Front { name, port: *port }).collect::<Vec<_>>();
            let (flags, upload) = zirbana_shares::traefik::fronted(&fronting)?;
            let staged = parts(&project, held, &[], &daemon, &flags, &upload)?;
            let steps = zirbana_docker::planned(&project, &[], &staged, &ProjectObservation::default())?;
            Ok((record, select_acquisitions(&steps, [&pinned]), steps))
        })
        .await?;
        record.instances.remove(&instance).ok_or_else(unrecorded)
    };
    let server = match Box::pin(found()).await? {
        Some(server) => server,
        None => Box::pin(made()).await?,
    };
    let unmade = match templated(&held(&instance, &server), &named).await? {
        Template::Marked => false,
        Template::Unmarked => {
            fixed(&held(&instance, &server), Fixture::Unmade { database: &named }).await?;
            true
        }
        Template::Absent => true,
    };
    if unmade {
        let owner = fixture_owner();
        let holds = if files.is_some() { CredentialKind::Migrated } else { CredentialKind::Login };
        let record = draw_credentials(&Record { instances: BTreeMap::from([(instance.clone(), server.clone())]) }, &instance, [(named.as_str(), holds)], UnwrapErr(SysRng));
        let stored = record.instances.get(&instance).ok_or_else(unrecorded)?;
        let share = Wanted { owner: &owner, spelling: &named, extensions: &postgres.extensions, folder: files.as_ref(), replicas: FIXTURE_REPLICAS, work: &[], lock: false };
        apply_shares(docker, &project, &instance, stored, &plan_shares(&Procedure::Postgres, docker, &project, &instance, stored, &[share], bound).await?).await?;
        fixed(&held(&instance, &server), Fixture::Template { database: &named }).await?;
    }
    drop(lock);
    let (copy, password) = (format!("{named}_{}", numbered(&held(&instance, &server)).await?), SecretString::from(Alphanumeric.sample_string(&mut UnwrapErr(SysRng), 32)));
    fixed(&held(&instance, &server), Fixture::Copy { database: &copy, template: &named, password: &password }).await?;
    let values = outputs(Connection::Database { spelling: &copy, password: &password }, &instance, member, &server.ports)?;
    let own = match asked.instance {
        FixtureInstance::Shared => None,
        FixtureInstance::Own => Some((project, called)),
    };
    Ok((FixtureLease { copy, instance, server, own }, values))
}

pub async fn release_fixture(docker: &Docker, FixtureLease { copy, instance, server, own }: FixtureLease) -> Result<(), DeploymentError> {
    match own {
        None => Ok(fixed(&held(&instance, &server), Fixture::Drop { database: &copy }).await?),
        Some((project, names)) => Ok(Box::pin(cleared(docker, &project, &names)).await?),
    }
}

fn fixture_owner() -> Owner { Owner::Backend { name: literal!(Name, FIXTURE) } }
