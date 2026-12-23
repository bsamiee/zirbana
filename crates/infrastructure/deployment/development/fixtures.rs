use core::num::NonZero;
use std::collections::{BTreeMap, BTreeSet};
use std::error::Report;
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::{io, slice};

use futures::future::OptionFuture;
use nonempty_collections::NEVec;
use rand::RngExt;
use rand::rand_core::UnwrapErr;
use rand::rngs::SysRng;
use secrecy::SecretString;
use tokio::runtime::Handle;
use validated::Validated;
use zirbana::literal;
use zirbana::names::Name;
use zirbana::reference::Owner;
use zirbana::resource::Request;
use zirbana::resource::connection::Property;
use zirbana::service::ServiceKind;
use zirbana_docker::containers::name_of;
use zirbana_docker::containers::ports::{bindings, published};
use zirbana_docker::images::ImageReference;
use zirbana_docker::projects::plan::Plan;
use zirbana_docker::projects::{self, removal};
use zirbana_docker::{Docker, DockerError, Project};
use zirbana_filesystem::locks::Access;
use zirbana_leases::{Isolation, LeaseRequest};
use zirbana_placement::PlanError;
use zirbana_placement::catalog::{Generated, Member, instance, ports, requirements};
use zirbana_placement::connection::{Connection, outputs};
use zirbana_placement::postgres::{EngineRole, Installation, POOLER, engine_role};
use zirbana_postgres::Server;
use zirbana_postgres::schema::definition::read;
use zirbana_postgres::template_databases::{CloneSpec, TemplateState, template_name};

use crate::containers::pinned;
use crate::host::lock;
use crate::host::paths::{Directory, EngineHome, Location, path_digest};
use crate::record::{self, CredentialKind, InstanceRecord, Record, assign_ports, draw, draw_credentials};
use crate::services::containers::{ServiceInstance, ServiceLifetime, specs};
use crate::services::ports::{Operations, apply_with_ports};
use crate::services::postgres::definition::PASSWORD;
use crate::services::postgres::schemas::SchemaInput;
use crate::services::postgres::{self, DatabaseRequest, endpoints, role_names, written};
use crate::services::{ServiceMode, ServiceTarget, service_containers};
use crate::{DeploymentError, ownership};

// --- [VALUES] --------------------------------------------------------------------------

const SERVICE: (ServiceKind, Member) = (ServiceKind::RelationalDatabase, Member::Postgres);

// --- [TYPES] ---------------------------------------------------------------------------

#[derive(Debug)]
pub(crate) struct Lease {
    allocation: Option<Allocation>,
    docker: Docker,
    runtime: Handle,
    bound: NonZero<usize>,
}

#[derive(Debug)]
enum Allocation {
    Server(Project),
    Database { copy: String, instance: Name, server: record::Instance },
}

impl Lease {
    pub(crate) async fn acquire(
        docker: &Docker,
        home: EngineHome<'_>,
        owner: &projects::Owner,
        root: &Path,
        asked: LeaseRequest<Request>,
        bound: NonZero<usize>,
    ) -> Result<(Self, Vec<(Property, SecretString)>), DeploymentError> {
        let runtime = Handle::try_current().map_err(io::Error::other)?;
        let postgres = match &asked.request {
            Request::Postgres(postgres) => postgres,
            other => return Err(DeploymentError::Unfixed { category: ServiceKind::from(other) }),
        };
        let (category, member) = SERVICE;
        let instance = instance(category);
        let schema = OptionFuture::from(postgres.structure.as_ref().map(async |structure| read(&root.join(&*structure.folder)).await.map(|files| (Arc::new(files), structure)))).await.transpose()?;
        let database = template_name(&serde_jcs::to_vec(&asked.request)?, schema.as_ref().map(|(files, _)| &**files));
        let schema = schema.map(|(files, structure)| SchemaInput::new(files, structure));
        let installation = Installation::requested([(database.as_str(), &postgres.extensions)]).map_err(postgres::invalid(&instance))?;
        let dedicated = matches!(asked.instance, Isolation::Exclusive) || installation.dedicated();
        let scope = match dedicated {
            true => Some(format!("{:032x}", UnwrapErr(SysRng).random::<u128>())),
            false if installation != Installation::default() => Some(template_name(&serde_jcs::to_vec(&installation)?, None)),
            false => None,
        };
        let project = ownership::fixture(owner.clone(), scope.as_deref());
        let guarding = OptionFuture::from((!dedicated).then(|| lock(home.path(Location::FixtureLock { instance: &project.container_name(&instance) }), Access::Exclusive))).await.transpose()?;
        let reader = engine_role(&database, EngineRole::Reader);
        let provisioned = async |server| {
            let backend = Owner::Backend { name: literal!(Name, "fixture") };
            let migrator = schema.as_ref().map(|_| engine_role(&database, EngineRole::Migrator));
            let logins = [database.as_str(), reader.as_str()].into_iter().chain(migrator.as_deref()).map(|role| (role, CredentialKind::Login));
            let mut record = draw_credentials(Record { instances: BTreeMap::from([(instance.clone(), server)]) }, &instance, logins, UnwrapErr(SysRng));
            let request = DatabaseRequest { schema: schema.as_ref(), ..DatabaseRequest::new((&backend, &database), (&postgres.extensions, &postgres.settings), postgres.limits, 1) };
            let target = ServiceTarget { docker, project: &project, stored: record.stored(&instance)?, bound };
            let (_, failures) = postgres::reconcile(target, &[request], async |_| Ok(())).await?;
            NEVec::try_from_vec(failures).map_or(Ok(()), |failures| Err(DeploymentError::Driver(failures)))?;
            record.instances.remove(&instance).ok_or_else(|| DeploymentError::from(PlanError::unrecorded(&instance)))
        };
        let mut lease = Self { allocation: None, docker: docker.clone(), runtime, bound };
        let prepared = async {
            let server = Box::pin(fixture_server(docker, (&project, owner, &instance), &installation, bound, dedicated.then_some(&mut lease.allocation))).await?;
            if dedicated {
                let server = provisioned(server).await?;
                let stored = InstanceRecord { name: &instance, instance: &server };
                let connection = Connection::Database { spelling: &database, password: stored.credential(&database, Generated::Password)?, reader: stored.credential(&reader, Generated::Password)? };
                return Ok(outputs(connection, category, &instance, member, &server.ports)?);
            }
            let server = match connect(&instance, &server, bound)?.template_state(&database).await? {
                TemplateState::Ready => server,
                incomplete @ (TemplateState::Absent | TemplateState::Incomplete) => {
                    if incomplete == TemplateState::Incomplete {
                        connect(&instance, &server, bound)?.drop_incomplete_template(&database).await?;
                    }
                    let server = provisioned(server).await?;
                    connect(&instance, &server, bound)?.mark_template(&database).await?;
                    server
                }
            };
            drop(guarding);
            let clones = connect(&instance, &server, bound)?;
            let copy = format!("{database}_{}", clones.next_clone_number().await?);
            let [password, reader_password] = [(); 2].map(|()| draw(Generated::Password, &mut UnwrapErr(SysRng)));
            let values = outputs(Connection::Database { spelling: &copy, password: &password, reader: &reader_password }, category, &instance, member, &server.ports)?;
            lease.allocation = Some(Allocation::Database { copy: copy.clone(), instance: instance.clone(), server: server.clone() });
            let clone = CloneSpec {
                database: &copy,
                roles: &role_names(&copy),
                writer_password: &password,
                reader_password: &reader_password,
                template: &database,
                template_roles: &role_names(&database),
                settings: &written(&postgres.settings),
            };
            clones.clone_database(clone).await.inspect_err(|_| lease.allocation = None)?;
            Ok(values)
        }
        .await;
        match prepared {
            Ok(values) => Ok((lease, values)),
            Err(source) => DeploymentError::cleaned(Err(source), lease.release().await),
        }
    }

    pub(crate) async fn release(&mut self) -> Result<(), DeploymentError> {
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

// --- [OPERATIONS] ----------------------------------------------------------------------

fn connect<'record>(name: &'record Name, instance: &'record record::Instance, bound: NonZero<usize>) -> Result<Server<'record>, DeploymentError> {
    Ok(postgres::server(endpoints(InstanceRecord { name, instance })?, bound))
}

async fn release(docker: &Docker, allocation: &Allocation, bound: NonZero<usize>) -> Result<(), DeploymentError> {
    match allocation {
        Allocation::Database { copy, instance, server } => Ok(connect(instance, server, bound)?.drop_clone(copy, &role_names(copy)).await?),
        Allocation::Server(project) => {
            let projects::Owner { home, session, engine } = project.owner.as_ref().ok_or_else(|| DockerError::Missing { subject: project.to_string() })?;
            Ok(docker.remove_scope(removal::Scope { namespace: &project.namespace, home, engine, session: Some(session), project: Some(&project.name) }, bound).await?)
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
    (project, owner, instance): (&Project, &projects::Owner, &Name),
    installation: &Installation,
    bound: NonZero<usize>,
    mut allocation: Option<&mut Option<Allocation>>,
) -> Result<record::Instance, DeploymentError> {
    let (category, member) = SERVICE;
    let (daemon, observed) = tokio::join!(docker.daemon(), docker.observe_project(project, bound));
    let (daemon, observed) = Validated::from(daemon).map2(observed.map_or_else(Validated::Fail, Validated::Good), |daemon, observed| (daemon, observed)).ok()?;
    let units = [None, Some(POOLER)].map(|unit| ownership::unit(project, instance, unit)).into_iter().collect::<Result<Vec<_>, _>>().map_err(PlanError::from)?;
    let [primary, pooler] = units.iter().map(|unit| observed.containers.iter().find(|held| name_of(held) == Some(unit))).collect::<Vec<_>>()[..] else {
        return Err(PlanError::unrecorded(instance).into());
    };
    let secrets = match primary {
        Some(held) => {
            let environment = held.config.iter().flat_map(|config| config.env.iter().flatten()).filter_map(|setting| setting.split_once('='));
            let password = { environment }.find_map(|(variable, value)| (variable == PASSWORD).then_some(value));
            let password = password.ok_or_else(|| DeploymentError::Unexposed { instance: instance.clone(), secret: Generated::Password })?;
            BTreeMap::from([(Generated::Password, SecretString::from(password))])
        }
        None => {
            let required = requirements(category, member).ok_or(DeploymentError::Formless { category, member })?;
            required.secrets.iter().map(|&secret| (secret, draw(secret, &mut UnwrapErr(SysRng)))).collect()
        }
    };
    let bound_ports = [primary, pooler].into_iter().flatten().flat_map(|held| bindings(held.host_config.as_ref().and_then(|host| host.port_bindings.as_ref())));
    let kept = bound_ports.filter_map(|(inside, _, outside)| Some((inside.strip_suffix("/tcp")?.parse().ok()?, outside?))).collect();
    let fresh = Record { instances: BTreeMap::from([(instance.clone(), record::Instance { secrets, ports: kept, ..record::Instance::default() })]) };
    let image = pinned(&installation.image());
    let mut first = Some(observed);
    let applying = apply_with_ports((docker, &daemon, project), slice::from_ref(instance), bound, BTreeSet::new(), fresh, async |client, engine, refusing: &BTreeSet<NonZero<u16>>, prior| {
        let live = match first.take() {
            Some(seen) => seen,
            None => client.observe_project(project, bound).await?,
        };
        let (record, _) = assign_ports(prior, ports(member).iter().map(|&port| (instance, port)), &published(&live.containers), refusing)?;
        let stored = record.stored(instance)?.instance;
        let mut containers = service_containers(SERVICE, instance, ServiceMode::Fixture, &stored.secrets)?;
        let parameters = installation.parameters(&BTreeMap::new()).map_err(postgres::invalid(instance))?;
        containers.first_mut().command.extend(parameters.into_iter().flat_map(|(name, value)| ["-c".to_owned(), format!("{name}={value}")]));
        let service = ServiceInstance { name: instance.clone(), image: ImageReference::from(&image), category, member, containers, ports: &stored.ports };
        let plan = Plan::new(project, &[], &specs(project, vec![service], &[], engine, ServiceLifetime::Session(owner))?, &live)?;
        allocation.take().into_iter().for_each(|slot| *slot = Some(Allocation::Server(project.clone())));
        Ok((record, Operations { images: plan.images([&image])?, plan, ..Operations::default() }))
    });
    let (mut record, failed) = applying.await?;
    NEVec::try_from_vec(failed).map_or(Ok(()), |errors| Err(DeploymentError::Driver(errors)))?;
    record.instances.remove(instance).ok_or_else(|| PlanError::unrecorded(instance).into())
}
