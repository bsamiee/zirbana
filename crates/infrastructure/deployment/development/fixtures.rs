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
use zirbana::host::paths::{Directory, EngineHome, Location, path_digest};
use zirbana::literal;
use zirbana::names::Name;
use zirbana::reference::Owner;
use zirbana::resource::Request;
use zirbana::resource::connection::Property;
use zirbana::service::ServiceKind;
use zirbana_docker::containers::ports::published;
use zirbana_docker::images::ImageReference;
use zirbana_docker::projects::plan::Plan;
use zirbana_docker::projects::removal::Scope;
use zirbana_docker::{Docker, DockerError, Project};
use zirbana_filesystem::locks::Access;
use zirbana_leases::Isolation;
use zirbana_placement::PlanError;
use zirbana_placement::catalog::postgres::installation::Installation;
use zirbana_placement::catalog::postgres::{EngineRole, POOLER, engine_role};
use zirbana_placement::catalog::{Generated, Member, Requirements, instance, ports, requirements};
use zirbana_placement::connection::{Connection, outputs};
use zirbana_postgres::PostgresError;
use zirbana_postgres::schema::definition::read;
use zirbana_postgres::template_databases::{CloneSpec, TemplateState, template_name};
use zirbana_state::record::{CredentialKind, Instance, Record, ShareCredentials, assign_ports, draw, draw_credentials};

use crate::host::lock;
use crate::services::assembly::{Formed, PartLifetime, parts};
use crate::services::definitions::postgres::{PASSWORD, configure};
use crate::services::definitions::{ServiceMode, services};
use crate::services::postgres::{DatabaseRequest, role_names, settings};
use crate::services::{Operations, apply_with_ports};
use crate::shares::{postgres_address, postgres_server, reconcile_databases, review_databases};
use crate::{DeploymentError, containers, ownership};

// --- [TYPES] ---------------------------------------------------------------------------

#[derive(Debug)]
pub struct Lease {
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

impl Lease {
    pub async fn acquire(
        docker: &Docker,
        home: EngineHome<'_>,
        owner: &zirbana_docker::projects::Owner,
        root: &Path,
        asked: zirbana_leases::LeaseRequest<Request>,
        bound: NonZero<usize>,
    ) -> Result<(Self, Vec<(Property, SecretString)>), DeploymentError> {
        let runtime = Handle::try_current().map_err(io::Error::other)?;
        let postgres = match &asked.request {
            Request::Postgres(postgres) => Ok(postgres),
            other => Err(DeploymentError::Unfixed { category: ServiceKind::from(other) }),
        }?;
        let (category, member) = (ServiceKind::RelationalDatabase, Member::Postgres);
        let (instance, machine) = (instance(category), requirements(category, member).ok_or(DeploymentError::Formless { category, member })?);
        let files = OptionFuture::from(postgres.structure.as_ref().map(async |structure| {
            let folder = root.join(&*structure.folder);
            read(&folder).await.map_err(|error| DeploymentError::from(PostgresError::from(error)))
        }))
        .await
        .transpose()?;
        let database = template_name(&serde_jcs::to_vec(&asked.request)?, files.as_ref());
        let installation =
            Installation::requested([(database.as_str(), &postgres.extensions)]).map_err(|source| DeploymentError::Unsupported { target: instance.clone(), reason: source.to_string() })?;
        let dedicated = matches!(asked.instance, Isolation::Exclusive) || installation.dedicated();
        let scope = match dedicated {
            true => Some(format!("{:032x}", UnwrapErr(SysRng).random::<u128>())),
            false if installation != Installation::default() => Some(template_name(&serde_jcs::to_vec(&installation)?, None)),
            false => None,
        };
        let project = ownership::fixture(owner.clone(), scope.as_deref());
        let guarding = OptionFuture::from((!dedicated).then(|| lock(home.path(Location::FixtureLock { instance: &project.container_name(&instance) }), Access::Exclusive))).await.transpose()?;
        let unrecorded = || PlanError::Unrecorded { instance: instance.clone() };
        let reader = engine_role(&database, EngineRole::Reader);
        let provisioned = async |server| {
            let owner = Owner::Backend { name: literal!(Name, "fixture") };
            let migrator = files.as_ref().map(|_| engine_role(&database, EngineRole::Migrator));
            let logins = [database.as_str(), reader.as_str()].into_iter().chain(migrator.as_deref()).map(|role| (role, CredentialKind::Login));
            let mut record = draw_credentials(Record { instances: BTreeMap::from([(instance.clone(), server)]) }, &instance, logins, UnwrapErr(SysRng));
            let stored = record.instances.get(&instance).ok_or_else(unrecorded)?;
            let schema = files.as_ref().zip(postgres.structure.as_ref()).map(|(files, structure)| (files, &structure.allow));
            let request = DatabaseRequest { limits: postgres.limits, ..DatabaseRequest::new(&owner, &database, &postgres.extensions, &postgres.settings, schema, 1) };
            let (changes, failures) = review_databases(docker, &project, &instance, stored, &[request], bound).await?;
            NEVec::try_from_vec(failures).map_or(Ok(()), Err)?;
            let (_, rejected) = reconcile_databases(docker, &project, &instance, stored, &changes, bound).await?;
            NEVec::try_from_vec(rejected).map_or(Ok(()), Err)?;
            record.instances.remove(&instance).ok_or_else(|| DeploymentError::from(unrecorded()))
        };
        let mut lease = Self { allocation: None, docker: docker.clone(), runtime, bound };
        let prepared = async {
            let server = Box::pin(fixture_server(docker, (&project, owner, &instance), (category, member, machine), &installation, bound, dedicated.then_some(&mut lease.allocation))).await?;
            if dedicated {
                let server = provisioned(server).await?;
                let login = |role| match server.shares.get(role) {
                    Some(ShareCredentials::Login { password } | ShareCredentials::Migrated { password, .. }) => Ok(password),
                    _ => Err(unrecorded()),
                };
                let connection = Connection::Database { spelling: &database, password: login(database.as_str())?, reader: login(reader.as_str())? };
                Ok(outputs(connection, category, &instance, member, &server.ports)?)
            } else {
                let origin = postgres_server(postgres_address(&instance, &server)?, bound);
                let template = origin.template_state(&database).await?;
                let server = match template {
                    TemplateState::Ready => server,
                    TemplateState::Absent | TemplateState::Incomplete => {
                        OptionFuture::from((template == TemplateState::Incomplete).then(|| origin.drop_incomplete_template(&database))).await.transpose()?;
                        let server = provisioned(server).await?;
                        postgres_server(postgres_address(&instance, &server)?, bound).mark_template(&database).await?;
                        server
                    }
                };
                drop(guarding);
                let clones = postgres_server(postgres_address(&instance, &server)?, bound);
                let copy = format!("{database}_{}", clones.next_clone_number().await?);
                let mut random = UnwrapErr(SysRng);
                let (password, reader_password) = (draw(Generated::Password, &mut random), draw(Generated::Password, &mut random));
                let connection = Connection::Database { spelling: &copy, password: &password, reader: &reader_password };
                let values = outputs(connection, category, &instance, member, &server.ports)?;
                lease.allocation = Some(Allocation::Database { copy: copy.clone(), instance: instance.clone(), server: server.clone() });
                let clone = CloneSpec {
                    database: &copy,
                    roles: &role_names(&copy),
                    writer_password: &password,
                    reader_password: &reader_password,
                    template: &database,
                    template_roles: &role_names(&database),
                    settings: &settings(&postgres.settings),
                };
                let result = clones.clone_database(clone).await;
                match result {
                    Ok(()) => Ok(values),
                    Err(failure) => {
                        lease.allocation = None;
                        Err(failure.into())
                    }
                }
            }
        }
        .await;
        match prepared {
            Ok(values) => Ok((lease, values)),
            Err(source) => DeploymentError::cleaned(Err(source), lease.release().await),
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

impl Drop for Lease {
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
        Allocation::Database { copy, instance, server } => Ok(postgres_server(postgres_address(instance, server)?, bound).drop_clone(copy, &role_names(copy)).await?),
        Allocation::Server(project) => {
            let zirbana_docker::projects::Owner { home, session, engine } = project.owner.as_ref().ok_or_else(|| DockerError::Missing { subject: project.to_string() })?;
            Ok(docker.remove_scope(Scope { namespace: &project.namespace, home, engine, session: Some(session), project: Some(&project.name) }, bound).await?)
        }
    }
}

pub(crate) async fn source_root(home: &Path) -> io::Result<PathBuf> {
    let home = home.to_owned();
    tokio::task::spawn_blocking(move || {
        let working = fs_err::canonicalize(".")?;
        let checkouts = match fs_err::read_dir(EngineHome::User(&home).path(Location::Directory(Directory::Checkouts))) {
            Err(absent) if absent.kind() == io::ErrorKind::NotFound => Vec::new(),
            listed => listed?.map(|entry| entry.map(|entry| entry.file_name())).collect::<io::Result<_>>()?,
        };
        let known = working.ancestors().find(|ancestor| checkouts.iter().any(|name| name.as_encoded_bytes().ends_with(path_digest(ancestor).as_bytes()))).map(Path::to_owned);
        Ok(known.unwrap_or(working))
    })
    .await
    .map_err(io::Error::from)?
}

async fn fixture_server(
    docker: &Docker,
    (project, owner, instance): (&Project, &zirbana_docker::projects::Owner, &Name),
    (category, member, machine): (ServiceKind, Member, Requirements),
    installation: &Installation,
    bound: NonZero<usize>,
    mut allocation: Option<&mut Option<Allocation>>,
) -> Result<Instance, DeploymentError> {
    let (daemon, observed) = tokio::join!(docker.daemon(), docker.observe_project(project, bound));
    let (daemon, observed) = Validated::from(daemon).map2(observed.map_or_else(Validated::Fail, Validated::Good), |daemon, observed| (daemon, observed)).ok()?;
    let primary = project.container_name(instance);
    let pooler = ownership::unit(project, instance, Some(POOLER)).map_err(|source| PlanError::Refused(NEVec::new(source)))?;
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
            machine.secrets.iter().map(|&secret| (secret, draw(secret, &mut random))).collect()
        }
    };
    let port_map = [(&primary, previous), (&pooler, found(&pooler))]
        .into_iter()
        .flat_map(|(name, held)| {
            held.into_iter().flat_map(|held| held.host_config.iter()).flat_map(|host| host.port_bindings.iter().flatten()).filter_map(move |(exposed, host)| {
                let exposed = exposed.strip_suffix("/tcp")?;
                let host = host.iter().flatten().find_map(|binding| binding.host_port.as_deref())?;
                let unported = |_: ParseIntError| DockerError::Missing { subject: format!("published port of container {name}") };
                Some(exposed.parse().map_err(unported).and_then(|exposed| host.parse().map_err(unported).map(|host| (exposed, host))))
            })
        })
        .collect::<Result<_, DockerError>>()?;
    let fresh = Record { instances: BTreeMap::from([(instance.clone(), Instance { secrets, ports: port_map, ..Instance::default() })]) };
    let pinned = containers::pinned(&installation.image());
    let unrecorded = || PlanError::Unrecorded { instance: instance.clone() };
    let mut first = Some(observed);
    let mut applied = apply_with_ports((docker, &daemon, project), slice::from_ref(instance), bound, BTreeSet::new(), fresh, async |client, engine, refusing: &BTreeSet<NonZero<u16>>, prior| {
        let live = match first.take() {
            Some(seen) => seen,
            None => client.observe_project(project, bound).await?,
        };
        let (record, _) = assign_ports(prior, ports(member).iter().map(|&port| (instance, port)), &published(&live.containers), refusing)?;
        let stored = record.instances.get(instance).ok_or_else(unrecorded)?;
        let mut services = services((category, member), instance, ServiceMode::Fixture, &stored.secrets)
            .map_err(|missing| DeploymentError::Undrawn { instance: instance.clone(), secrets: missing })?
            .ok_or(DeploymentError::Formless { category, member })?;
        configure(services.first_mut(), installation, &BTreeMap::new()).map_err(|source| DeploymentError::Unsupported { target: instance.clone(), reason: source.to_string() })?;
        let held = vec![Formed { instance: instance.clone(), image: ImageReference::from(&pinned), category, member, services, ports: &stored.ports }];
        let (flags, upload) = crate::services::fronted(&held)?;
        let staged = parts(project, held, &[], engine, &flags, &upload, PartLifetime::Session(owner))?;
        let plan = Plan::new(project, &[], &staged, &live)?;
        allocation.take().into_iter().for_each(|slot| *slot = Some(Allocation::Server(project.clone())));
        Ok((record, Operations { images: plan.images([&pinned])?, plan, reloads: Vec::new(), volumes: Vec::new(), handovers: BTreeSet::new() }))
    })
    .await?;
    applied.effects?;
    applied.record.instances.remove(instance).ok_or_else(|| unrecorded().into())
}
