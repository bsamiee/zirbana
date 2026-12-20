use core::num::{NonZero, ParseIntError};
use std::collections::{BTreeMap, BTreeSet};
use std::error::Report;
use std::path::{Path, PathBuf};
use std::{io, slice};

use futures::future::OptionFuture;
use nonempty_collections::NEVec;
use rand::RngExt;
use rand::rand_core::UnwrapErr;
use rand::rngs::SysRng;
use secrecy::SecretString;
use tokio::runtime::Handle;
use validated::Validated;
use zirbana_docker::container::{Formed, PartLifetime, parts, published};
use zirbana_docker::endpoint::{Docker, observe_daemon};
use zirbana_docker::error::DockerError;
use zirbana_docker::project::{Project, SessionHome, name};
use zirbana_docker::rollout::observe_project;
use zirbana_docker::sweep::clear_fixture;
use zirbana_document::catalog::postgres::installation::Installation;
use zirbana_document::catalog::postgres::{EngineRole, PASSWORD, POOLER, engine_role};
use zirbana_document::catalog::{MachineForm, Member, Property, ServiceMode, form, instance, ports};
use zirbana_document::category::Category;
use zirbana_document::identity::Owner;
use zirbana_document::literal;
use zirbana_document::names::Name;
use zirbana_document::secret::Generated;
use zirbana_document::service::Request;
use zirbana_document::session::{FIXTURE, FixtureInstance, FixtureParams, Label};
use zirbana_image::acquisition::{Image, select_acquisitions};
use zirbana_plan::connection::{Connection, outputs};
use zirbana_plan::error::PlanError;
use zirbana_plan::folder::{EngineHome, Own, kept};
use zirbana_shares::postgres::Desired;
use zirbana_shares::postgres::fixture::{FIXTURE_REPLICAS, Fixture, Template, fixed, numbered, template, templated};
use zirbana_shares::postgres::structure::{Declaration, read};
use zirbana_state::record::{CredentialKind, Instance, Record, ShareCredentials, assign_ports, draw, draw_credentials};

use crate::error::DeploymentError;
use crate::host::locked;
use crate::services::{Operations, apply_with_ports};
use crate::shares::{postgres_address, reconcile_databases, review_databases};

// --- [TYPES] ---------------------------------------------------------------------------

#[derive(Debug)]
pub struct FixtureLease {
    allocation: Option<Allocation>,
    docker: Docker,
    runtime: Handle,
    bound: NonZero<usize>,
}

#[derive(Debug)]
enum Allocation {
    Server(Project),
    Database { copy: String, instance: Name, server: Instance },
}

// --- [OPERATIONS] ----------------------------------------------------------------------

impl FixtureLease {
    pub async fn acquire(docker: &Docker, home: &Path, label: &Label, root: &Path, asked: FixtureParams, bound: NonZero<usize>) -> Result<(Self, Vec<(Property, SecretString)>), DeploymentError> {
        let runtime = Handle::try_current().map_err(io::Error::other)?;
        let postgres = match &asked.request {
            Request::Postgres(postgres) => Ok(postgres),
            other => Err(DeploymentError::Unfixed { category: Category::from(other) }),
        }?;
        let (category, member) = (Category::RelationalDatabase, Member::Postgres);
        let (instance, machine) = (instance(category), form(category, member).ok_or(DeploymentError::Formless { category, member })?);
        let engine = EngineHome::User(home);
        let files = OptionFuture::from(postgres.structure.as_ref().map(async |structure| {
            let folder = root.join(&*structure.folder);
            read(&folder).await.map_err(DeploymentError::from)
        }))
        .await
        .transpose()?;
        let database = template(&serde_jcs::to_vec(&asked.request)?, files.as_ref());
        let installation =
            Installation::requested([(database.as_str(), &postgres.extensions)]).map_err(|source| DeploymentError::Unsupported { target: instance.clone(), reason: source.to_string() })?;
        let dedicated = matches!(asked.instance, FixtureInstance::Own) || installation.dedicated();
        let scope = match dedicated {
            true => Some(format!("{:032x}", UnwrapErr(SysRng).random::<u128>())),
            false if installation != Installation::default() => Some(template(&serde_jcs::to_vec(&installation)?, None)),
            false => None,
        };
        let project = Project::Fixture { label: label.clone(), home: Some(SessionHome::new(engine)?), scope };
        let guarding = OptionFuture::from((!dedicated).then(|| locked(kept(engine, Own::FixtureLock { instance: &name(&project, &instance) }), fs_err::File::lock))).await.transpose()?;
        let unrecorded = || PlanError::Unrecorded { instance: instance.clone() };
        let reader = engine_role(&database, EngineRole::Reader);
        let provisioned = async |server| {
            let owner = Owner::Backend { name: literal!(Name, FIXTURE) };
            let migrator = files.as_ref().map(|_| engine_role(&database, EngineRole::Migrator));
            let logins = [database.as_str(), reader.as_str()].into_iter().chain(migrator.as_deref()).map(|role| (role, CredentialKind::Login));
            let mut record = draw_credentials(Record { instances: BTreeMap::from([(instance.clone(), server)]) }, &instance, logins, UnwrapErr(SysRng));
            let stored = record.instances.get(&instance).ok_or_else(unrecorded)?;
            let share = Desired {
                owner: &owner,
                spelling: &database,
                extensions: &postgres.extensions,
                settings: &postgres.settings,
                folder: files.as_ref().map(|files| Declaration { files, allow: postgres.structure.as_ref().map_or(&[], |structure| structure.allow.as_slice()) }),
                replicas: FIXTURE_REPLICAS,
                work: &[],
                sender_replicas: &BTreeMap::new(),
            };
            let (changes, failures) = review_databases(docker, &project, &instance, stored, &[share], bound).await?;
            NEVec::try_from_vec(failures).map_or(Ok(()), Err)?;
            let (_, failures) = reconcile_databases(docker, &project, &instance, stored, &changes).await?;
            NEVec::try_from_vec(failures).map_or(Ok(()), Err)?;
            record.instances.remove(&instance).ok_or_else(|| DeploymentError::from(unrecorded()))
        };
        let mut lease = Self { allocation: dedicated.then(|| Allocation::Server(project.clone())), docker: docker.clone(), runtime, bound };
        let prepared = async {
            let server = Box::pin(fixture_server(docker, engine, &project, &instance, (category, member, machine), &installation, bound)).await?;
            match dedicated {
                true => {
                    let server = provisioned(server).await?;
                    let login = |role| match server.shares.get(role) {
                        Some(ShareCredentials::Login { password } | ShareCredentials::Migrated { password, .. }) => Ok(password),
                        _ => Err(unrecorded()),
                    };
                    let connection = Connection::Database { spelling: &database, password: login(database.as_str())?, reader: login(reader.as_str())? };
                    Ok(outputs(connection, &instance, member, &server.ports)?)
                }
                false => {
                    let address = postgres_address(&instance, &server)?;
                    let template = templated(address, &database).await?;
                    let server = match template {
                        Template::Marked => server,
                        Template::Absent | Template::Unmarked => {
                            OptionFuture::from((template == Template::Unmarked).then(async || fixed(address, Fixture::Unmade { database: &database }).await)).await.transpose()?;
                            let server = provisioned(server).await?;
                            fixed(postgres_address(&instance, &server)?, Fixture::Template { database: &database }).await?;
                            server
                        }
                    };
                    drop(guarding);
                    let address = postgres_address(&instance, &server)?;
                    let copy = format!("{database}_{}", numbered(address).await?);
                    let mut random = UnwrapErr(SysRng);
                    let (password, reader) = (draw(Generated::Password, &mut random), draw(Generated::Password, &mut random));
                    let connection = Connection::Database { spelling: &copy, password: &password, reader: &reader };
                    let values = outputs(connection, &instance, member, &server.ports)?;
                    lease.allocation = Some(Allocation::Database { copy: copy.clone(), instance: instance.clone(), server: server.clone() });
                    let result = fixed(address, Fixture::Copy { settings: &postgres.settings, database: &copy, template: &database, password: &password, reader: &reader }).await;
                    match result {
                        Ok(()) => Ok(values),
                        Err(failure) => {
                            lease.allocation = None;
                            Err(failure.into())
                        }
                    }
                }
            }
        }
        .await;
        match prepared {
            Ok(values) => Ok((lease, values)),
            Err(source) => match lease.release().await {
                Ok(()) => Err(source),
                Err(cleanup) => Err(DeploymentError::FixtureCleanup { source: Box::new(source), cleanup: Box::new(cleanup) }),
            },
        }
    }

    pub async fn release(&mut self) -> Result<(), DeploymentError> {
        if let Some(allocation) = self.allocation.as_ref() {
            release(&self.docker, allocation, self.bound).await?;
            self.allocation = None;
        }
        Ok(())
    }
}

impl Drop for FixtureLease {
    fn drop(&mut self) {
        if let Some(allocation) = self.allocation.take() {
            let (docker, bound) = (self.docker.clone(), self.bound);
            drop(self.runtime.spawn(async move {
                release(&docker, &allocation, bound).await.unwrap_or_else(|error| tracing::warn!(error = %Report::new(error), "could not release the abandoned fixture"));
            }));
        }
    }
}

async fn release(docker: &Docker, allocation: &Allocation, bound: NonZero<usize>) -> Result<(), DeploymentError> {
    match allocation {
        Allocation::Database { copy, instance, server } => Ok(fixed(postgres_address(instance, server)?, Fixture::Drop { database: copy }).await?),
        Allocation::Server(project) => Ok(clear_fixture(docker, project, bound).await?),
    }
}

pub(crate) async fn source_root(home: &Path) -> io::Result<PathBuf> {
    let home = home.to_owned();
    tokio::task::spawn_blocking(move || {
        let working = fs_err::canonicalize(".")?;
        let engine = EngineHome::User(&home);
        let mut named = working.ancestors().map(|ancestor| fs_err::exists(kept(engine, Own::Root { root: ancestor })).map(|kept| kept.then_some(ancestor)));
        let known = named.find_map(Result::transpose).transpose()?.map(Path::to_owned);
        Ok(known.unwrap_or(working))
    })
    .await
    .map_err(io::Error::from)?
}

async fn fixture_server(
    docker: &Docker,
    home: EngineHome<'_>,
    project: &Project,
    instance: &Name,
    (category, member, machine): (Category, Member, MachineForm),
    installation: &Installation,
    bound: NonZero<usize>,
) -> Result<Instance, DeploymentError> {
    let (daemon, observed) = tokio::join!(observe_daemon(docker), observe_project(docker, project, bound));
    let (daemon, observed) = Validated::from(daemon).map2(observed.map_or_else(Validated::Fail, Validated::Good), |daemon, observed| (daemon, observed)).ok()?;
    let primary = name(project, instance);
    let pooler = zirbana_docker::project::unit(project, instance, Some(POOLER)).map_err(|source| DockerError::Refused(NEVec::new(source)))?;
    let found = |name: &str| observed.containers.iter().find(|held| held.name.as_deref().is_some_and(|held| held.trim_start_matches('/') == name));
    let previous = found(&primary);
    let secrets = match previous {
        Some(held) => {
            let password = held
                .config
                .iter()
                .flat_map(|config| config.env.iter().flatten())
                .filter_map(|setting| setting.split_once('='))
                .find_map(|(variable, value)| (variable == PASSWORD).then_some(value))
                .ok_or_else(|| DeploymentError::Unexposed { instance: instance.clone(), secret: Generated::Password })?;
            BTreeMap::from([(Generated::Password, SecretString::from(password))])
        }
        None => {
            let mut random = UnwrapErr(SysRng);
            machine.secrets().iter().map(|&secret| (secret, draw(secret, &mut random))).collect()
        }
    };
    let port_map = [(&primary, previous), (&pooler, found(&pooler))]
        .into_iter()
        .flat_map(|(name, held)| {
            held.into_iter().flat_map(|held| held.host_config.iter()).flat_map(|host| host.port_bindings.iter().flatten()).filter_map(move |(exposed, host)| {
                let exposed = exposed.strip_suffix("/tcp")?;
                let host = host.iter().flatten().find_map(|binding| binding.host_port.as_deref())?;
                let unported = |source: ParseIntError| DockerError::Ported { container: name.clone(), source };
                Some(exposed.parse().map_err(unported).and_then(|exposed| host.parse().map_err(unported).map(|host| (exposed, host))))
            })
        })
        .collect::<Result<_, DockerError>>()?;
    let fresh = Record { instances: BTreeMap::from([(instance.clone(), Instance { secrets, ports: port_map, ..Instance::default() })]) };
    let pinned = Image::resolve(installation.image());
    let unrecorded = || PlanError::Unrecorded { instance: instance.clone() };
    let mut first = Some(observed);
    let mut applied = apply_with_ports(docker, &daemon, slice::from_ref(instance), bound, fresh, async |docker, daemon, refusing: &BTreeSet<NonZero<u16>>, previous| {
        let observed = match first.take() {
            Some(seen) => seen,
            None => observe_project(docker, project, bound).await?,
        };
        let (record, _) = assign_ports(previous, ports(member).iter().map(|&port| (instance, port)), &published(&observed.containers), refusing)?;
        let stored = record.instances.get(instance).ok_or_else(unrecorded)?;
        let mut services = machine.services(instance, ServiceMode::Fixture, &stored.secrets).map_err(|secrets| DeploymentError::Undrawn { instance: instance.clone(), secrets })?;
        installation.configure(services.first_mut(), &BTreeMap::new()).map_err(|source| DeploymentError::Unsupported { target: instance.clone(), reason: source.to_string() })?;
        let held = vec![Formed { instance: instance.clone(), image: pinned.selector(), category, member, services, ports: &stored.ports }];
        let (flags, upload) = zirbana_shares::traefik::fronted(zirbana_docker::container::fronts(&held)?.iter().map(|front| (&front.name, front.listen, front.upstream)))?;
        let staged = parts(project, held, &[], daemon, &flags, &upload, PartLifetime::Session(home))?;
        let steps = zirbana_docker::rollout::planned(project, &[], &staged, &observed)?;
        Ok((record, Operations { images: select_acquisitions(&steps, [&pinned]), steps, reloads: Vec::new(), volumes: Vec::new(), handovers: Default::default() }))
    })
    .await?;
    applied.effects?;
    applied.record.instances.remove(instance).ok_or_else(|| unrecorded().into())
}
