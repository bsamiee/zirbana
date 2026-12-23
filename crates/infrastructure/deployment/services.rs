use core::iter;
use core::num::NonZero;
use std::collections::{BTreeMap, BTreeSet, HashMap};
use std::path::{Path, PathBuf};
use std::sync::Arc;

use futures::future::OptionFuture;
use futures::{StreamExt, stream};
use itertools::Itertools;
use nonempty_collections::NEVec;
use oci_spec::distribution::Reference;
use rand::rand_core::UnwrapErr;
use rand::rngs::SysRng;
use zirbana::app::process::{Restart, Start, Supervision};
use zirbana::container::Container;
use zirbana::names::Name;
use zirbana::reference::Owner;
use zirbana::resource::postgres::Setting;
use zirbana_docker::containers::files::Upload;
use zirbana_docker::images::ImageReference;
use zirbana_docker::projects::Observation;
use zirbana_docker::projects::plan::Plan;
use zirbana_docker::{Daemon, Docker, DockerError, Project};
use zirbana_jobs::postgres::schema::QueueDefinition;
use zirbana_object_storage::seaweedfs::BucketSpec;
use zirbana_placement::PlanError;
use zirbana_placement::catalog::postgres::installation::Installation;
use zirbana_placement::catalog::postgres::{EngineRole, InstallationError, engine_role};
use zirbana_placement::catalog::{Member, Requirements, Routing, interface, ports, requirements};
use zirbana_placement::connection::{Bindings, Credential, ServiceEndpoint, Serving};
use zirbana_placement::services::{Instance, Share, ShareKind};
use zirbana_postgres::PostgresError;
use zirbana_postgres::schema::definition::{DeclaredSchema, read};
use zirbana_registry::PinnedImage;
use zirbana_state::errors::StateFailure;
use zirbana_state::record::{CredentialKind, CredentialRequest, OwnershipConflict, Placement, Record, ShareCredentials, VolumeObservation, draw_credentials, draw_secrets};

use self::assembly::{Formed, PartLifetime};
use self::definitions::{ServiceMode, traefik};
use self::postgres::{DatabaseRequest, hazard_kind};
use self::queues::{QueueRequest, queue_definitions, roles};
use crate::host::Host;
use crate::ingress::ContainerScope;
use crate::plan::container_plan;
use crate::shares::{self, RecordError, ShareRequests};
use crate::{DeploymentError, DriverError, containers};

pub mod assembly;
pub mod definitions;
pub mod postgres;
pub mod queues;

// --- [MODELS] --------------------------------------------------------------------------

struct SchemaInput {
    files: Arc<BTreeMap<PathBuf, Vec<u8>>>,
    source: zirbana::resource::postgres::Structure,
    digest: String,
}

pub(crate) struct SchemaInputs(BTreeMap<Name, BTreeMap<Owner, Arc<SchemaInput>>>);

impl SchemaInputs {
    pub(crate) async fn capture<'placement, P: 'placement>(root: &Path, instances: impl IntoIterator<Item = &'placement Instance<P>>, bound: NonZero<usize>) -> (Self, Vec<DriverError>) {
        let requested = instances
            .into_iter()
            .flat_map(|instance| {
                instance.shares.iter().filter_map(move |share| match &share.kind {
                    ShareKind::Database { structure: Some(sql), .. } => Some((instance.name(), &share.owner, sql)),
                    _ => None,
                })
            })
            .collect::<Vec<_>>();
        let folders = requested.iter().map(|&(_, _, sql)| sql.folder.as_path()).collect::<BTreeSet<_>>();
        let (files, failed): (BTreeMap<_, _>, Vec<_>) = stream::iter(folders)
            .map(async |folder| read(&root.join(folder)).await.map(|files| (folder, Arc::new(files))).map_err(|error| DriverError::from(PostgresError::from(error))))
            .buffered(bound.get())
            .collect::<Vec<_>>()
            .await
            .into_iter()
            .partition_result();
        let inputs = requested.into_iter().filter_map(|(instance, owner, sql)| {
            let files = Arc::clone(files.get(sql.folder.as_path())?);
            let allowed_hazards = sql.allow.iter().copied().map(hazard_kind).collect();
            let digest = DeclaredSchema { files: &files, allowed_hazards: &allowed_hazards }.approval_digest();
            Some((instance.clone(), [(owner.clone(), Arc::new(SchemaInput { files, source: sql.clone(), digest }))]))
        });
        (Self(zirbana::errors::grouped(inputs)), failed)
    }

    pub(crate) fn digests(&self) -> impl Iterator<Item = (&Name, &Owner, &str)> {
        self.0.iter().flat_map(|(instance, shares)| shares.iter().map(move |(owner, input)| (instance, owner, input.digest.as_str())))
    }

    fn get(&self, instance: &Name, owner: &Owner) -> Option<&Arc<SchemaInput>> { self.0.get(instance)?.get(owner) }
}

struct Request<'definition> {
    share: &'definition Share,
    schema: Option<Arc<SchemaInput>>,
    queues: Vec<QueueDefinition>,
    relay_targets: usize,
    producers: BTreeMap<String, usize>,
}

impl Request<'_> {
    fn database(&self) -> Option<DatabaseRequest<'_>> {
        let share = self.share;
        let ShareKind::Database { extensions, settings, limits, .. } = &share.kind else { return None };
        let schema = self.schema.as_deref().map(|input| (&*input.files, &input.source.allow));
        let queues = QueueRequest { definitions: &self.queues, relay_targets: self.relay_targets, producers: &self.producers };
        Some(DatabaseRequest { queues, limits: *limits, ..DatabaseRequest::new(&share.owner, &share.spelling, extensions, settings, schema, share.replicas) })
    }

    fn logins(&self) -> impl Iterator<Item = (String, CredentialKind)> {
        let spelling = &self.share.spelling;
        let owner = match self.share.kind {
            ShareKind::Bucket(_) => CredentialKind::Key,
            _ => CredentialKind::Login,
        };
        let readers = matches!(self.share.kind, ShareKind::Database { .. }).then_some(EngineRole::Reader);
        let migration = self.schema.as_ref().map(|_| EngineRole::Migrator);
        let generated = readers.into_iter().chain(migration).map(|role| engine_role(spelling, role)).chain(roles(spelling, &self.queues));
        iter::once((spelling.clone(), owner)).chain(generated.map(|role| (role, CredentialKind::Login)))
    }
}

struct Service<'definition> {
    source: &'definition Instance,
    requirements: Requirements,
    volume: Option<String>,
    installation: Option<Installation>,
    requests: Vec<Request<'definition>>,
}

pub(crate) struct Volume {
    instance: Name,
    unit: String,
    postgres: Option<Installation>,
}

pub(crate) struct Operations {
    pub images: Vec<PinnedImage>,
    pub plan: Plan,
    pub reloads: Vec<postgres::Reload>,
    pub volumes: Vec<Volume>,
    pub handovers: BTreeSet<String>,
}

pub(crate) struct ServiceApplication {
    pub created: BTreeSet<(Name, String)>,
    pub failures: Option<NEVec<DriverError>>,
}

// --- [SERVICES] ------------------------------------------------------------------------

pub(crate) struct Services<'definition> {
    pub project: &'definition Project,
    bound: NonZero<usize>,
    entries: Vec<Service<'definition>>,
    unlocked: Vec<(Name, String)>,
    postgres: &'definition BTreeMap<String, Setting>,
}

impl<'definition> Services<'definition> {
    pub(crate) async fn resolve(
        root: &Path,
        project: &'definition Project,
        instances: &'definition [Instance],
        postgres: &'definition BTreeMap<String, Setting>,
        bound: NonZero<usize>,
    ) -> Result<Self, DeploymentError> {
        let (inputs, failures) = SchemaInputs::capture(root, instances, bound).await;
        NEVec::try_from_vec(failures).map_or(Ok(()), |errors| Err(DeploymentError::Driver(errors)))?;
        Self::resolve_captured(project, instances, postgres, bound, &inputs)
    }

    pub(crate) fn resolve_captured(
        project: &'definition Project,
        instances: &'definition [Instance],
        postgres: &'definition BTreeMap<String, Setting>,
        bound: NonZero<usize>,
        inputs: &SchemaInputs,
    ) -> Result<Self, DeploymentError> {
        let transfers = Bindings::new(instances).transfer_counts();
        let unlocked = instances
            .iter()
            .filter(|part| interface(part.category).routing == Routing::Proxied)
            .flat_map(|instance| {
                instance.shares.iter().filter(|share| matches!(share.kind, ShareKind::Bucket(policy) if !policy.lock)).map(move |share| (instance.name().clone(), share.spelling.clone()))
            })
            .collect::<Vec<_>>();
        let mut entries = Vec::with_capacity(instances.len());
        let mut failures = Vec::new();
        for source in instances {
            let (category, member, instance) = (source.category, source.placed, source.name());
            let requirements = requirements(category, member).ok_or(DeploymentError::Formless { category, member })?;
            match member {
                Member::Postgres | Member::Valkey | Member::Redis | Member::Seaweedfs | Member::Traefik => (),
                Member::Cloudflared | Member::Rustfs | Member::Zitadel => return Err(RecordError::Tenants { member }.into()),
            }
            let (requests, errors): (Vec<_>, Vec<_>) = source
                .shares
                .iter()
                .map(|share| {
                    let (schema, (queues, producers)) = match &share.kind {
                        ShareKind::Database { structure, queues, streams, .. } => {
                            let schema = structure
                                .as_ref()
                                .map(|sql| {
                                    inputs
                                        .get(instance, &share.owner)
                                        .filter(|input| &input.source == sql)
                                        .cloned()
                                        .ok_or_else(|| DriverError::Io(std::io::Error::other(format!("no matching captured schema for {} on {instance}", share.owner))))
                                })
                                .transpose()?;
                            (schema, queue_definitions(queues, streams))
                        }
                        ShareKind::Identity(_) => return Err(DriverError::Unshared { owner: share.owner.clone(), category }),
                        ShareKind::Bucket(_) | ShareKind::Prefix => (None, (Vec::new(), BTreeMap::new())),
                    };
                    Ok(Request { share, schema, queues, relay_targets: transfers.get(&share.owner).copied().unwrap_or_default(), producers })
                })
                .partition_result();
            failures.extend(errors);
            let volume = requirements.volume.map(|_| project.container_name(instance));
            let databases = requests.iter().filter_map(|request| match &request.share.kind {
                ShareKind::Database { extensions, .. } => Some((request.share.spelling.as_str(), extensions)),
                _ => None,
            });
            let installation = (member == Member::Postgres)
                .then(|| Installation::requested(databases))
                .transpose()
                .map_err(|error| DeploymentError::Unsupported { target: instance.clone(), reason: error.to_string() })?;
            entries.push(Service { source, requirements, volume, installation, requests });
        }
        NEVec::try_from_vec(failures).map_or(Ok(Self { project, bound, entries, unlocked, postgres }), |errors| Err(DeploymentError::Driver(errors)))
    }

    pub(crate) fn names(&self) -> impl Iterator<Item = &Name> { self.entries.iter().map(|part| part.source.name()) }

    pub(crate) fn volumes(&self) -> impl Iterator<Item = &Name> { self.entries.iter().filter(|part| part.volume.is_some()).map(|part| part.source.name()) }

    pub(crate) fn ports(&self) -> impl Iterator<Item = (&Name, NonZero<u16>)> { self.entries.iter().flat_map(|part| ports(part.source.placed).iter().map(|&port| (part.source.name(), port))) }

    pub(crate) fn reserved_ports(&self) -> BTreeSet<NonZero<u16>> {
        self.entries.iter().filter(|part| part.source.placed == Member::Traefik).flat_map(|_| [traefik::ADMINISTRATION.port, traefik::PING_PORT]).collect()
    }

    pub(crate) fn credentials(&self, previous: Record, observed: &Observation) -> Result<Record, StateFailure> {
        let claimed = observed.volumes.iter().map(|volume| volume.name.clone()).collect::<BTreeSet<_>>();
        let displaced = self.entries.iter().filter(|part| part.volume.is_some()).find_map(|part| {
            let default = zirbana_placement::catalog::instance(part.source.category);
            let volume = self.project.container_name(&default);
            (default != *part.source.name() && !previous.instances.contains_key(&default) && claimed.contains(&volume))
                .then(|| StateFailure::Misplaced { volume, instance: part.source.name().clone() })
        });
        displaced.map_or(Ok(()), Err)?;
        let volumes = observed.volumes.iter().map(|volume| (&volume.name, volume)).collect::<BTreeMap<_, _>>();
        let retained = self
            .entries
            .iter()
            .filter_map(|part| {
                let stored = previous.instances.get(part.source.name())?;
                let volume = part.volume.as_ref()?;
                lost_volume(stored, volume, volumes.get(volume).copied())
            })
            .collect();
        NEVec::try_from_vec(retained).map_or(Ok(()), |errors| Err(StateFailure::Ownership(errors)))?;
        let wanted = self.entries.iter().map(|part| CredentialRequest { instance: part.source.name().clone(), volume: part.volume.as_deref(), secrets: part.requirements.secrets });
        let mut drawn = draw_secrets(previous, &wanted.collect::<Vec<_>>(), &claimed, UnwrapErr(SysRng)).map_err(StateFailure::Lost)?;
        self.entries.iter().filter(|part| part.installation.is_some() && part.volume.as_ref().is_some_and(|volume| !claimed.contains(volume))).for_each(|part| {
            drawn.instances.entry(part.source.name().clone()).or_default().postgres = Some(Box::default());
        });
        Ok(self.entries.iter().fold(drawn, |pending, part| {
            let logins = part.requests.iter().flat_map(Request::logins).collect::<Vec<_>>();
            draw_credentials(pending, part.source.name(), logins.iter().map(|(key, kind)| (key.as_str(), *kind)), UnwrapErr(SysRng))
        }))
    }

    pub(crate) async fn changes(
        &self,
        record: &Record,
        (host, docker, daemon): (&Host, &Docker, &Daemon),
        (containers, ingress, private): (&[Container<Supervision<Start, Restart, NonZero<u16>>>], Option<ContainerScope<'_>>, Option<&crate::network::connectivity::Publications>),
        mut observed: Observation,
        lifetime: PartLifetime<'_>,
        images: Option<&HashMap<Reference, PinnedImage>>,
    ) -> Result<Operations, DeploymentError> {
        let mut servers = BTreeMap::new();
        let mut volumes = Vec::new();
        let formed = self.entries.iter().map(|part| {
            let (instance, category, member) = (part.source.name().clone(), part.source.category, part.source.placed);
            let stored = record.instances.get(&instance).ok_or_else(|| PlanError::Unrecorded { instance: instance.clone() })?;
            let mut services = definitions::services((category, member), &instance, ServiceMode::Deployed, &stored.secrets)
                .map_err(|secrets| DeploymentError::Undrawn { instance: instance.clone(), secrets })?
                .ok_or(DeploymentError::Formless { category, member })?;
            let (pinned, postgres) = match &part.installation {
                Some(requested) => {
                    let unit = self.project.container_name(&instance);
                    let unsupported = |source: InstallationError| DeploymentError::Unsupported { target: instance.clone(), reason: source.to_string() };
                    let installation =
                        if observed.volumes.iter().any(|volume| volume.name == unit) { requested.clone().preserving(stored.postgres.as_deref()).map_err(unsupported)? } else { requested.clone() };
                    let settings = installation.parameters(self.postgres).map_err(unsupported)?;
                    let pinned = containers::pinned(&installation.image());
                    servers.insert(unit, (settings, stored.system_identifier, shares::postgres_address(&instance, stored)?));
                    postgres::startup(services.first_mut());
                    (pinned, Some(installation))
                }
                None => (containers::pinned(member.image()), None),
            };
            if let Some(unit) = &part.volume {
                volumes.push(Volume { instance: instance.clone(), unit: unit.clone(), postgres });
            }
            Ok::<_, DeploymentError>((Formed { instance, image: ImageReference::from(&pinned), category, member, services, ports: &stored.ports }, pinned))
        });
        let (formed, members): (Vec<_>, Vec<_>) = formed.collect::<Result<Vec<_>, _>>()?.into_iter().unzip();
        let (flags, upload) = fronted(&formed)?;
        let mut parts = assembly::parts(self.project, formed, containers, daemon, &flags, &upload, lifetime)?;
        private.map(|private| private.publish(&mut parts, self.entries.iter().map(|part| (part.source.name(), part.source.category)), record, &observed)).transpose()?;
        let reloads = postgres::configure(docker, &mut parts, &mut observed, servers, self.bound).await?;
        observed.retained_containers.extend(ingress.and_then(|scope| scope.retained).into_iter().flatten().cloned());
        let origin = ingress.and_then(|scope| Some((scope.origin?, scope.routed)));
        let (pulled, plan) = container_plan(self.project, (containers, origin), &parts, &observed, (host, docker, daemon), lifetime, (images, self.bound)).await?;
        let handovers = ingress
            .into_iter()
            .flat_map(|scope| {
                let retained = observed.containers.iter().filter(move |container| scope.protects(container)).filter_map(|container| ContainerScope::declared(self.project, container));
                scope.routed.iter().cloned().chain(retained)
            })
            .map(|id| self.project.container_name(id.name()))
            .collect();
        Ok(Operations { images: plan.images(iter::chain(&pulled, &members))?, plan, reloads, volumes, handovers })
    }

    pub(crate) async fn reconcile(
        &self,
        docker: &Docker,
        record: &Record,
        before: impl AsyncFn(&Name, &shares::SharePlan) -> Result<(), DeploymentError>,
    ) -> Result<ServiceApplication, DeploymentError> {
        let before = &before;
        let results = stream::iter(&self.entries)
            .map(async |part| {
                let instance = part.source.name();
                let outcome = async {
                    let stored = record.instances.get(instance).ok_or_else(|| DriverError::from(PlanError::Unrecorded { instance: instance.clone() }))?;
                    let requests = match part.source.placed {
                        Member::Postgres => ShareRequests::Postgres(part.requests.iter().filter_map(Request::database).collect()),
                        Member::Valkey | Member::Redis => ShareRequests::KeyValue(part.requests.iter().map(|request| request.share.spelling.as_str()).collect()),
                        Member::Seaweedfs => ShareRequests::Seaweedfs(
                            part.requests
                                .iter()
                                .filter_map(|request| {
                                    let ShareKind::Bucket(zirbana_placement::services::BucketPolicy { public, expire, lock }) = request.share.kind else { return None };
                                    let expiration_days = expire.map(|days| NonZero::<u32>::try_from(days.0).unwrap_or(NonZero::<u32>::MAX));
                                    Some((request.share.spelling.as_str(), BucketSpec { public, expiration_days, append_only: lock }))
                                })
                                .collect(),
                        ),
                        Member::Traefik => ShareRequests::Traefik(&self.unlocked),
                        member @ (Member::Cloudflared | Member::Rustfs | Member::Zitadel) => return Err(DriverError::from(RecordError::Tenants { member }).into()),
                    };
                    shares::review(requests, docker, self.project, instance, stored, self.bound).await.map(|(plan, refused)| (stored, plan, refused))
                }
                .await;
                let (created, failures) = match outcome {
                    Ok((stored, plan, mut reviewed)) => {
                        before(instance, &plan).await?;
                        let (created, applied) =
                            shares::reconcile(docker, self.project, instance, stored, &plan, self.bound).await.unwrap_or_else(|failures| (BTreeSet::new(), failures.into_iter().collect()));
                        reviewed.extend(applied);
                        (created, reviewed)
                    }
                    Err(failures) => (BTreeSet::new(), failures.into_iter().collect()),
                };
                Ok::<_, DeploymentError>((created.into_iter().map(move |database| (instance.clone(), database)), failures))
            })
            .buffered(self.bound.get())
            .collect::<Vec<_>>()
            .await;
        let (created, failures): (Vec<_>, Vec<_>) = results.into_iter().collect::<Result<Vec<_>, _>>()?.into_iter().unzip();
        Ok(ServiceApplication { created: created.into_iter().flatten().collect(), failures: NEVec::try_from_vec(failures.into_iter().flatten().collect()) })
    }
}

pub(crate) fn fronted(services: &[Formed<'_>]) -> Result<(Vec<String>, Upload), DeploymentError> {
    let fronts = assembly::fronts(services)?;
    let (flags, file) = crate::ingress::proxies::listeners(fronts.iter().map(|front| (&front.name, front.listen, front.upstream)))?;
    let (uid, gid) = traefik::USER;
    Ok((flags, Upload { path: traefik::FRONTS.to_owned(), uid, gid, bytes: file.into(), .. }))
}

// --- [OPERATIONS] ----------------------------------------------------------------------

pub(crate) fn lost_volume(stored: &zirbana_state::record::Instance, volume: &str, current: Option<&bollard::models::Volume>) -> Option<OwnershipConflict> {
    stored.volume_conflict(volume, current.map_or(VolumeObservation::Missing, |held| VolumeObservation::Present { created_at: volume_created(held) }))
}

fn volume_created(held: &bollard::models::Volume) -> Option<jiff::Timestamp> { held.created_at.as_deref()?.parse().ok() }

async fn retained(docker: &Docker, state: &mut Record, volumes: Vec<Volume>, bound: NonZero<usize>, complete: bool) -> Vec<DriverError> {
    use std::io;

    let conflict = |reason| DriverError::from(io::Error::other(StateFailure::Ownership(NEVec::new(reason))));
    let rows = &state.instances;
    let results = stream::iter(volumes)
        .map(async |volume| {
            let Some(row) = rows.get(&volume.instance) else {
                let failure = PlanError::Unrecorded { instance: volume.instance.clone() };
                return (volume, Err(failure.into()));
            };
            let held = match docker.api().inspect_volume(&volume.unit).await {
                Err(error @ bollard::errors::Error::DockerResponseServerError { status_code: 404, .. }) => match row.volume_conflict(&volume.unit, VolumeObservation::Missing) {
                    Some(reason) => return (volume, Err(conflict(reason))),
                    None if !complete => return (volume, Ok(None)),
                    None => return (volume, Err(error.into())),
                },
                Err(error) => return (volume, Err(error.into())),
                Ok(held) => held,
            };
            let created = volume_created(&held);
            if let Some(reason) = row.volume_conflict(&volume.unit, VolumeObservation::Present { created_at: created }) {
                return (volume, Err(conflict(reason)));
            }
            let cluster = OptionFuture::from(volume.postgres.is_some().then(|| postgres::system(docker, &volume.unit, row.system_identifier))).await.transpose();
            (volume, Ok(Some((created, cluster))))
        })
        .buffered(bound.get())
        .collect::<Vec<_>>()
        .await;
    results
        .into_iter()
        .filter_map(|(volume, outcome)| {
            let retain = || {
                let Some((created, cluster)) = outcome? else { return Ok(()) };
                let row = state.instances.get_mut(&volume.instance).ok_or_else(|| DriverError::from(PlanError::Unrecorded { instance: volume.instance.clone() }))?;
                row.volume_created_at = created;
                row.system_identifier = cluster?.or(row.system_identifier);
                row.postgres = volume.postgres.map(Box::new);
                Ok(())
            };
            retain().err()
        })
        .collect()
}

pub(crate) struct PortApplication {
    pub record: Record,
    pub effects: Result<(), NEVec<DriverError>>,
}

pub(crate) async fn apply_with_ports(
    (docker, daemon, project): (&Docker, &Daemon, &Project),
    parts: &[Name],
    bound: NonZero<usize>,
    mut refused: BTreeSet<NonZero<u16>>,
    mut record: Record,
    mut prepare: impl AsyncFnMut(&Docker, &Daemon, &BTreeSet<NonZero<u16>>, Record) -> Result<(Record, Operations), DeploymentError>,
) -> Result<PortApplication, DeploymentError> {
    loop {
        let (mut next, Operations { images, plan, reloads, volumes, handovers }) = prepare(docker, daemon, &refused, record).await?;
        let applied = docker.apply_plan(project, plan, images, &handovers, bound).await;
        let mut failed = match applied {
            Ok(()) => stream::iter(reloads).map(async |pending| pending.apply(docker).await).buffered(bound.get()).filter_map(async |result| result.err()).collect::<Vec<_>>().await,
            Err(errors) => {
                let pending = parts.iter().filter_map(|instance| next.instances.get(instance)).flat_map(|instance| instance.ports.values()).collect::<BTreeSet<_>>();
                let allocated = errors
                    .iter()
                    .map(|error| match error {
                        DockerError::PortAllocated { port, .. } if pending.contains(port) && !refused.contains(port) => Some(*port),
                        _ => None,
                    })
                    .collect::<Option<BTreeSet<_>>>();
                match allocated {
                    Some(occupied) => {
                        refused.extend(occupied);
                        record = next;
                        continue;
                    }
                    None => errors.into_iter().map(DriverError::from).collect(),
                }
            }
        };
        let complete = failed.is_empty();
        failed.extend(retained(docker, &mut next, volumes, bound, complete).await);
        return Ok(PortApplication { record: next, effects: NEVec::try_from_vec(failed).map_or(Ok(()), Err) });
    }
}

pub(crate) async fn database_identity(docker: &Docker, project: &Project, instance: &Name, database: &str) -> Result<zirbana_state::journal::DatabaseIdentity, DriverError> {
    let unit = shares::container(project, instance, None)?;
    postgres::database_identity(docker, &unit, database).await
}

pub(crate) fn serving(record: &Record) -> BTreeMap<Name, Serving<'_>> {
    record
        .instances
        .iter()
        .map(|(instance, kept)| {
            let credentials = kept.shares.iter().map(|(spelling, share)| {
                let credential = match share {
                    ShareCredentials::Login { password } | ShareCredentials::Migrated { password, .. } => Credential::Password(password),
                    ShareCredentials::Key { id, secret } => Credential::Key { id, secret },
                };
                (spelling.as_str(), credential)
            });
            (instance.clone(), Serving { endpoint: ServiceEndpoint::Machine(&kept.ports), credentials: credentials.collect() })
        })
        .collect()
}

pub(crate) fn state_placement(instance: &Instance) -> Placement<'_, impl Clone + Iterator<Item = (&str, &Owner)>> {
    Placement {
        name: instance.name(),
        category: instance.category,
        member: instance.placed,
        declared: instance.declared().is_some(),
        shares: instance.shares.iter().map(|share| (share.spelling.as_str(), &share.owner)),
    }
}
