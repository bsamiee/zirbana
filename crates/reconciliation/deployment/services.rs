use core::iter;
use core::num::NonZero;
use std::collections::{BTreeMap, BTreeSet};
use std::path::PathBuf;

use futures::future::OptionFuture;
use futures::{StreamExt, stream};
use itertools::Itertools;
use nonempty_collections::NEVec;
use rand::rand_core::UnwrapErr;
use rand::rngs::SysRng;
use zirbana_docker::{Daemon, Docker, DockerError, Formed, PartLifetime, Project, ProjectObservation, Steps, changed, name};
use zirbana_document::postgres::{EngineRole, Installation, Setting, engine_role};
use zirbana_document::{Container, Keep, MachineForm, Member, Name, Restart, Routing, ServiceMode, Start, form, interface, ports};
use zirbana_image::{Image, acquire, select_acquisitions};
use zirbana_plan::{Credential, Instance, PlanError, Serving, Share, ShareKind};
use zirbana_shares::postgres::{Declaration, Row, read, roles, sql, structure_hash, worked};
use zirbana_shares::{Procedure, Wanted};
use zirbana_state::{CredentialKind, CredentialRequest, Record, ShareCredentials, StateError, draw_credentials, draw_secrets};

use crate::plan::steps;
use crate::shares::{apply_shares, plan_shares};
use crate::{DeploymentError, DriverError, Host};

// --- [MODELS] --------------------------------------------------------------------------

struct Request<'definition> {
    share: &'definition Share,
    files: Option<BTreeMap<PathBuf, Vec<u8>>>,
    work: Vec<Row>,
    sender_replicas: BTreeMap<String, usize>,
}

impl Request<'_> {
    fn wanted(&self) -> Wanted<'_> {
        let share = self.share;
        let (extensions, settings, folder) = match &share.kind {
            ShareKind::Database { extensions, settings, structure, .. } => {
                let folder = self.files.as_ref().zip(structure.as_ref()).map(|(files, source)| Declaration { files, allow: &source.allow });
                (extensions, settings, folder)
            }
            _ => (const { &BTreeSet::new() }, const { &BTreeMap::new() }, None),
        };
        let bucket = match share.kind {
            ShareKind::Bucket(policy) => Some(policy),
            _ => None,
        };
        Wanted { owner: &share.owner, spelling: &share.spelling, extensions, settings, folder, replicas: share.replicas, work: &self.work, sender_replicas: &self.sender_replicas, bucket }
    }

    fn logins(&self) -> impl Iterator<Item = (String, CredentialKind)> {
        let spelling = &self.share.spelling;
        let owner = match self.share.kind {
            ShareKind::Bucket(_) => CredentialKind::Key,
            _ => CredentialKind::Login,
        };
        let readers = matches!(self.share.kind, ShareKind::Database { .. }).then_some(EngineRole::Reader);
        let migration = self.files.as_ref().map(|_| EngineRole::Migrator);
        let generated = readers.into_iter().chain(migration).map(|role| engine_role(spelling, role)).chain(roles(spelling, &self.work));
        iter::once((spelling.clone(), owner)).chain(generated.map(|role| (role, CredentialKind::Login)))
    }
}

struct Service<'definition> {
    name: Name,
    source: &'definition Instance,
    form: MachineForm,
    volume: Option<String>,
    procedure: Procedure,
    installation: Option<Installation>,
    requests: Vec<Request<'definition>>,
}

pub(crate) struct Volume {
    instance: Name,
    unit: String,
    postgres: Option<Installation>,
}

pub(crate) struct Operations {
    pub images: Vec<Image>,
    pub steps: Steps,
    pub reloads: Vec<postgres::Reload>,
    pub volumes: Vec<Volume>,
}

// --- [SERVICES] ------------------------------------------------------------------------

pub(crate) struct Services<'definition> {
    pub project: &'definition Project,
    bound: NonZero<usize>,
    entries: Vec<Service<'definition>>,
    postgres: &'definition BTreeMap<String, Setting>,
}

impl<'definition> Services<'definition> {
    pub(crate) async fn resolve(
        project: &'definition Project,
        instances: &'definition [Instance],
        postgres: &'definition BTreeMap<String, Setting>,
        bound: NonZero<usize>,
    ) -> Result<Self, DeploymentError> {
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
            let form = form(category, member).ok_or(DeploymentError::Formless { category, member })?;
            let procedure = match member {
                Member::Traefik => Procedure::Traefik { unlocked: unlocked.clone() },
                _ => Procedure::try_from(member)?,
            };
            let (requests, errors): (Vec<_>, Vec<_>) = stream::iter(&source.shares)
                .map(async |share| {
                    let (files, (work, sender_replicas)) = match &share.kind {
                        ShareKind::Database { structure, queues, streams, .. } => {
                            let files = OptionFuture::from(structure.as_ref().map(|sql| read(sql.folder.as_path()))).await.transpose()?;
                            (files, worked(queues, streams))
                        }
                        ShareKind::Project => return Err(DriverError::Unshared { owner: share.owner.clone(), category }),
                        ShareKind::Bucket(_) | ShareKind::Prefix => (None, (Vec::new(), BTreeMap::new())),
                    };
                    Ok(Request { share, files, work, sender_replicas })
                })
                .buffered(bound.get())
                .collect::<Vec<_>>()
                .await
                .into_iter()
                .partition_result();
            failures.extend(errors);
            let volume = form.volume().map(|_| name(project, instance));
            let databases = requests.iter().filter_map(|request| match &request.share.kind {
                ShareKind::Database { extensions, .. } => Some((request.share.spelling.as_str(), extensions)),
                _ => None,
            });
            let installation =
                (member == Member::Postgres).then(|| Installation::requested(databases)).transpose().map_err(|reason| DeploymentError::Unsupported { target: instance.clone(), reason })?;
            entries.push(Service { name: instance.clone(), source, form, volume, procedure, installation, requests });
        }
        NEVec::try_from_vec(failures).map_or(Ok(Self { project, bound, entries, postgres }), |errors| Err(DeploymentError::Driver(errors)))
    }

    pub(crate) fn structures(&self) -> BTreeMap<&str, String> {
        self.entries
            .iter()
            .flat_map(|service| &service.requests)
            .filter_map(|request| {
                let pieces = request.files.as_ref()?.iter().filter(|(path, _)| sql(path)).flat_map(|(path, bytes)| [path.as_os_str().as_encoded_bytes(), bytes.as_slice()]);
                Some((request.share.spelling.as_str(), structure_hash(pieces)))
            })
            .collect()
    }

    pub(crate) fn names(&self) -> impl Iterator<Item = &Name> { self.entries.iter().map(|part| &part.name) }

    pub(crate) fn volumes(&self) -> impl Iterator<Item = &Name> { self.entries.iter().filter_map(|part| part.volume.as_ref().map(|_| &part.name)) }

    pub(crate) fn ports(&self) -> impl Iterator<Item = (&Name, NonZero<u16>)> { self.entries.iter().flat_map(|part| ports(part.source.placed).iter().map(|&port| (&part.name, port))) }

    pub(crate) fn credentials(&self, previous: Record, observed: &ProjectObservation) -> Result<Record, StateError> {
        let claimed = observed.volumes.iter().map(|volume| volume.name.clone()).collect::<BTreeSet<_>>();
        let displaced = self.entries.iter().filter(|part| part.volume.is_some()).find_map(|part| {
            let default = zirbana_document::instance(part.source.category);
            let unknown = (default != part.name && !previous.instances.contains_key(&default) && claimed.contains(&name(self.project, &default))).then_some(&default);
            unknown.map(|prior| StateError::Misplaced { volume: name(self.project, prior), instance: part.name.clone() })
        });
        if let Some(error) = displaced {
            return Err(error);
        }
        let retained = self
            .entries
            .iter()
            .filter_map(|part| {
                let stored = previous.instances.get(&part.name)?;
                let volume = part.volume.as_ref()?;
                let current = observed.volumes.iter().find(|held| &held.name == volume);
                lost_volume(stored, volume, current)
            })
            .collect();
        NEVec::try_from_vec(retained).map_or(Ok(()), |errors| Err(StateError::Ownership(errors)))?;
        let wanted = self.entries.iter().map(|part| CredentialRequest { instance: part.name.clone(), volume: part.volume.as_deref(), secrets: part.form.secrets() });
        let mut drawn = draw_secrets(previous, &wanted.collect::<Vec<_>>(), &claimed, UnwrapErr(SysRng)).map_err(StateError::Lost)?;
        self.entries.iter().filter(|part| part.installation.is_some() && part.volume.as_ref().is_some_and(|volume| !claimed.contains(volume))).for_each(|part| {
            drawn.instances.entry(part.name.clone()).or_default().postgres = Some(Box::default());
        });
        Ok(self.entries.iter().fold(drawn, |pending, part| {
            let logins = part.requests.iter().flat_map(Request::logins).collect::<Vec<_>>();
            draw_credentials(pending, &part.name, logins.iter().map(|(key, kind)| (key.as_str(), *kind)), UnwrapErr(SysRng))
        }))
    }

    pub(crate) async fn changes(
        &self,
        record: &Record,
        host: &Host,
        (docker, daemon): (&Docker, &Daemon),
        containers: &[Container<Keep<Start, Restart, NonZero<u16>>>],
        mut observed: ProjectObservation,
        lifetime: PartLifetime<'_>,
    ) -> Result<Operations, DeploymentError> {
        let mut servers = BTreeMap::new();
        let mut volumes = Vec::new();
        let formed = self.entries.iter().map(|part| {
            let (instance, category, member) = (part.name.clone(), part.source.category, part.source.placed);
            let stored = record.instances.get(&instance).ok_or_else(|| PlanError::Unrecorded { instance: instance.clone() })?;
            let mut services = part.form.services(&instance, ServiceMode::Deployed, &stored.secrets).map_err(|secrets| DeploymentError::Undrawn { instance: instance.clone(), secrets })?;
            let (image, postgres) = match &part.installation {
                Some(requested) => {
                    let unit = name(self.project, &instance);
                    let unsupported = |reason| DeploymentError::Unsupported { target: instance.clone(), reason };
                    let installation = match observed.volumes.iter().find(|volume| volume.name == unit) {
                        Some(_) => requested.clone().preserving(stored.postgres.as_deref()).map_err(unsupported)?,
                        None => requested.clone(),
                    };
                    let settings = installation.parameters(self.postgres).map_err(unsupported)?;
                    let image = Image::resolve(installation.image());
                    servers.insert(unit, (settings, stored.system_identifier));
                    postgres::startup(services.first_mut());
                    (image, Some(installation))
                }
                None => (Image::resolve(member), None),
            };
            if let Some(unit) = &part.volume {
                volumes.push(Volume { instance: instance.clone(), unit: unit.clone(), postgres });
            }
            Ok::<_, DeploymentError>((Formed { instance, image: image.selector(), category, member, services, ports: &stored.ports }, image))
        });
        let (formed, members): (Vec<_>, Vec<_>) = formed.collect::<Result<Vec<_>, _>>()?.into_iter().unzip();
        let (flags, upload) = zirbana_shares::traefik::fronted(&zirbana_docker::fronts(&formed)?)?;
        let mut parts = zirbana_docker::parts(self.project, formed, containers, daemon, &flags, &upload, lifetime)?;
        let reloads = postgres::configure(docker, &mut parts, &mut observed, servers, self.bound).await?;
        let (pulled, changes) = steps(self.project, containers, &parts, &observed, (host, docker, daemon), lifetime, self.bound).await?;
        Ok(Operations { images: select_acquisitions(&changes, iter::chain(&pulled, &members)), steps: changes, reloads, volumes })
    }

    pub(crate) async fn reconcile(&self, docker: &Docker, record: &Record) -> Result<(), DeploymentError> {
        let results = stream::iter(&self.entries)
            .map(async |part| -> Result<(), NEVec<DriverError>> {
                let instance = &part.name;
                let stored = record.instances.get(instance).ok_or_else(|| DriverError::from(PlanError::Unrecorded { instance: instance.clone() }))?;
                let requests = part.requests.iter().map(Request::wanted).collect::<Vec<_>>();
                let plan = plan_shares(&part.procedure, docker, self.project, instance, stored, &requests, self.bound).await?;
                apply_shares(docker, self.project, instance, stored, &plan).await
            })
            .buffered(self.bound.get())
            .collect::<Vec<_>>()
            .await;
        let failed = results.into_iter().filter_map(Result::err).flatten().collect::<Vec<_>>();
        NEVec::try_from_vec(failed).map_or(Ok(()), |errors| Err(errors.into()))
    }
}

// --- [OPERATIONS] ----------------------------------------------------------------------

pub(crate) fn lost_volume(stored: &zirbana_state::Instance, volume: &str, current: Option<&bollard::models::Volume>) -> Option<String> {
    let missing = stored.system_identifier.is_some() && current.is_none();
    let replaced = stored.volume_created_at.as_ref().is_some_and(|created| current.and_then(|held| held.created_at.as_ref()) != Some(created));
    (missing || replaced).then(|| format!("retained volume {volume} was lost or replaced"))
}

async fn retained(docker: &Docker, state: &mut Record, volumes: Vec<Volume>, bound: NonZero<usize>) -> Result<(), NEVec<DriverError>> {
    let rows = &state.instances;
    let results = stream::iter(volumes)
        .map(async |volume| {
            let previous = rows.get(&volume.instance).and_then(|row| row.system_identifier);
            let cluster = OptionFuture::from(volume.postgres.as_ref().map(|_| postgres::system(docker, &volume.unit, previous)));
            let (inventory, cluster) = tokio::join!(docker.inspect_volume(&volume.unit), cluster);
            Ok::<_, DriverError>((volume, inventory?.created_at, cluster.transpose()?))
        })
        .buffered(bound.get())
        .collect::<Vec<_>>()
        .await;
    let failures = results
        .into_iter()
        .filter_map(|result| {
            result
                .and_then(|(volume, created, system)| {
                    let row = state.instances.get_mut(&volume.instance).ok_or(PlanError::Unrecorded { instance: volume.instance })?;
                    row.postgres = volume.postgres.map(Box::new);
                    row.system_identifier = system;
                    row.volume_created_at = created;
                    Ok(())
                })
                .err()
        })
        .collect();
    NEVec::try_from_vec(failures).map_or(Ok(()), Err)
}

pub(crate) async fn apply_with_ports(
    docker: &Docker,
    daemon: &Daemon,
    parts: &[Name],
    bound: NonZero<usize>,
    mut record: Record,
    mut prepare: impl AsyncFnMut(&Docker, &Daemon, &BTreeSet<NonZero<u16>>, Record) -> Result<(Record, Operations), DeploymentError>,
) -> Result<Record, DeploymentError> {
    let mut refused = BTreeSet::new();
    loop {
        let (mut next, Operations { images, steps, reloads, volumes }) = prepare(docker, daemon, &refused, record).await?;
        let applied = crate::walk::applied::<_, _, DriverError>(async |image| acquire(docker, &image).await, async |step| Box::pin(changed(docker, step)).await, bound, images, steps).await;
        let Err(errors) = applied else {
            let failures = stream::iter(reloads).map(async |pending| pending.apply(docker).await).buffered(bound.get()).filter_map(async |result| result.err()).collect::<Vec<_>>().await;
            NEVec::try_from_vec(failures).map_or(Ok(()), |errors| Err(DeploymentError::Driver(errors)))?;
            retained(docker, &mut next, volumes, bound).await?;
            return Ok(next);
        };
        let pending = parts.iter().filter_map(|instance| next.instances.get(instance)).flat_map(|instance| instance.ports.values()).collect::<BTreeSet<_>>();
        let allocated = errors
            .iter()
            .map(|error| match error {
                DriverError::Docker(DockerError::Allocated { port, .. }) if pending.contains(port) && !refused.contains(port) => Some(*port),
                _ => None,
            })
            .collect::<Option<BTreeSet<_>>>();
        refused.extend(allocated.ok_or(errors)?);
        record = next;
    }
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
            (instance.clone(), Serving { ports: &kept.ports, credentials: credentials.collect() })
        })
        .collect()
}

// --- [COMPOSITION] ---------------------------------------------------------------------

pub(crate) mod postgres;
