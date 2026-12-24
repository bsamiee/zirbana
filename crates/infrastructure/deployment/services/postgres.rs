use core::num::NonZero;
use std::collections::{BTreeMap, BTreeSet};

use futures::{StreamExt, stream};
use nonempty_collections::{NEVec, NonEmptyIterator};
use secrecy::SecretString;
use strum::VariantArray;
use zirbana::errors::{Site, Subject};
use zirbana::names::Name;
use zirbana::reference::{Kind, Owner};
use zirbana::resource::postgres::{Extension, InvalidSettings, Limits, Setting};
use zirbana_placement::PlanError;
use zirbana_placement::catalog::Generated;
use zirbana_placement::postgres::{EngineRole, Installation, POOLER_PORT, PORT, engine_role};
use zirbana_postgres::databases::{ChangeTarget, DatabaseRefusal, ServerSpec};
use zirbana_postgres::docker::{Configuration, Ports};
use zirbana_postgres::roles::RoleNames;
use zirbana_postgres::{DatabaseSpec, Endpoints, Server, docker};
use zirbana_registry::PinnedImage;

use self::queues::{QueueRequest, SCHEMA};
use self::schemas::SchemaInput;
use super::{ServiceTarget, raised};
use crate::containers::pinned;
use crate::record::{Instance, InstanceRecord};
use crate::worker::QueueActivity;
use crate::{DeploymentError, DriverError, RecordError};

// --- [MODULES] -------------------------------------------------------------------------

pub(crate) mod queues;
pub(crate) mod schemas;

// --- [VALUES] --------------------------------------------------------------------------

const OWNER: &str = "zirbana";

pub(crate) const RESERVED_SCHEMAS: &[&str] = &[SCHEMA];

// --- [TYPES] ---------------------------------------------------------------------------

#[derive(Debug)]
pub(crate) struct DatabaseRequest<'request> {
    pub(crate) owner: &'request Owner,
    pub(crate) native_name: &'request str,
    pub(crate) roles: RoleNames,
    pub(crate) extensions: BTreeMap<String, Option<String>>,
    pub(crate) settings: BTreeMap<String, String>,
    pub(crate) limits: Limits,
    pub(crate) replicas: usize,
    pub(crate) schema: Option<&'request SchemaInput>,
    pub(crate) queues: &'request QueueRequest,
}

impl<'request> DatabaseRequest<'request> {
    pub(crate) fn new((owner, native_name): (&'request Owner, &'request str), (extensions, settings): (&BTreeSet<Extension>, &BTreeMap<String, Setting>), limits: Limits, replicas: usize) -> Self {
        const NO_QUEUES: &QueueRequest = &QueueRequest { definitions: Vec::new(), relay_targets: 0, producers: BTreeMap::new() };
        let (extensions, settings) = (requested_extensions(extensions), written(settings));
        Self { owner, native_name, roles: role_names(native_name), extensions, settings, limits, replicas, schema: None, queues: NO_QUEUES }
    }

    pub(crate) fn spec(&self) -> DatabaseSpec<'_> {
        let Self { native_name, roles, extensions, settings, limits: Limits { reserved_connections, temp_file_percent }, replicas, schema, .. } = self;
        DatabaseSpec {
            name: native_name,
            roles,
            extensions,
            settings,
            schema: schema.map(SchemaInput::declared),
            replicas: *replicas,
            reserved_connections: *reserved_connections,
            temp_file_percent: *temp_file_percent,
        }
    }
}

#[derive(Debug)]
pub(crate) struct InstalledServer {
    pub(crate) image: PinnedImage,
    pub(crate) settings: BTreeMap<String, String>,
    pub(crate) memory: Option<NonZero<u64>>,
}

impl InstalledServer {
    pub(crate) fn new(installation: &Installation, settings: &BTreeMap<String, Setting>, (memory, servers): (Option<u64>, usize)) -> Result<Self, InvalidSettings> {
        let memory = memory.and_then(|bytes| NonZero::new(bytes / servers.max(1) as u64));
        Ok(Self { image: pinned(&installation.image()), settings: installation.parameters(settings)?, memory })
    }

    pub(crate) const fn configuration(&self) -> Configuration<'_> { Configuration { image: &self.image, settings: &self.settings, memory: self.memory } }
}

impl<'target> ServiceTarget<'target> {
    pub(crate) fn postgres(self) -> Result<docker::Server<'target>, RecordError> {
        let Self { docker, project, stored, bound } = self;
        let ports = Ports { server: stored.port(PORT)?, pooler: stored.port(POOLER_PORT)? };
        let (password, system) = (stored.secret(Generated::Password)?, stored.instance.system_identifier);
        Ok(docker::Server { docker, project, name: stored.name.as_ref(), ports, password, owner: OWNER, reserved_schemas: RESERVED_SCHEMAS, system, concurrency: bound })
    }
}

// --- [OPERATIONS] ----------------------------------------------------------------------

// --- [REQUESTS]

pub(crate) fn role_names(database: &str) -> RoleNames { RoleNames { additional: vec![engine_role(database, EngineRole::Mover)], ..RoleNames::derived(database) } }

pub(crate) fn requested_extensions(declared: &BTreeSet<Extension>) -> BTreeMap<String, Option<String>> {
    declared.iter().map(|extension| (extension.name().to_owned(), extension.version().map(str::to_owned))).collect()
}

pub(crate) fn written(settings: &BTreeMap<String, Setting>) -> BTreeMap<String, String> { settings.iter().map(|(name, value)| (name.to_ascii_lowercase(), value.to_string())).collect() }

pub(crate) fn invalid(instance: &Name) -> impl Fn(InvalidSettings) -> DeploymentError { move |source| DeploymentError::Unsupported { target: instance.clone(), reason: source.to_string() } }

// --- [SERVERS]

pub(crate) const fn server(endpoints: Endpoints<'_>, concurrency: NonZero<usize>) -> Server<'_> { Server { endpoints, owner: OWNER, reserved_schemas: RESERVED_SCHEMAS, concurrency, .. } }

pub(crate) fn endpoints(stored: InstanceRecord<'_>) -> Result<Endpoints<'_>, RecordError> {
    Ok(Endpoints { server: stored.port(PORT)?, pooler: Some(stored.port(POOLER_PORT)?), password: stored.secret(Generated::Password)?, .. })
}

pub(crate) fn recorded_roles(desired: &[DatabaseRequest<'_>], record: &Instance) -> BTreeMap<String, RoleNames> {
    let names = desired.iter().map(|request| request.native_name).chain(record.shares.keys().map(String::as_str)).collect::<BTreeSet<_>>();
    let generated = names.iter().flat_map(|name| EngineRole::VARIANTS.iter().map(move |&role| engine_role(name, role))).collect::<BTreeSet<_>>();
    names.into_iter().filter(|name| !generated.contains(*name)).map(|name| (name.to_owned(), role_names(name))).collect()
}

pub(crate) fn passwords(record: &Instance) -> BTreeMap<String, &SecretString> {
    record.shares.keys().filter_map(|role| Some((role.clone(), record.share_secret(role, Generated::Password)?))).collect()
}

pub(crate) fn refused(refusals: &NEVec<DatabaseRefusal>, instance: &Name, desired: &[DatabaseRequest<'_>]) -> PlanError {
    let refusals = refusals.nonempty_iter().map(|refusal| {
        let (database, field, reason) = match refusal {
            DatabaseRefusal::Connections { database, available } => (database, "limits", format!("`{instance}` leaves {available} connections to every replica of it")),
            DatabaseRefusal::SchemaManagement { database } => (database, "structure", "the database already took another folder".to_owned()),
            DatabaseRefusal::SchemaFile { database, path } => (database, "structure", format!("`{}` is no `.sql` file at the top of the folder, and nothing else runs", path.display())),
        };
        let owner = desired.iter().find(|request| request.native_name == database).map(|request| Subject::Owner(request.owner.clone()));
        Site::from(owner.unwrap_or_else(|| Subject::Named { kind: Kind::Instance, name: instance.clone() })).keys(&["postgres", field]).refuse(reason)
    });
    PlanError::Refused(refusals.collect())
}

// --- [RECONCILIATION]

pub(super) async fn reconcile(
    target: ServiceTarget<'_>,
    desired: &[DatabaseRequest<'_>],
    activity: &BTreeMap<String, QueueActivity>,
    before: impl AsyncFnOnce(&BTreeSet<String>) -> Result<(), DeploymentError>,
) -> Result<(BTreeSet<String>, Vec<DriverError>), DeploymentError> {
    let ServiceTarget { stored, .. } = target;
    let server = target.postgres()?;
    let databases = desired.iter().map(DatabaseRequest::spec).collect::<Vec<_>>();
    let (recorded, logins) = (recorded_roles(desired, stored.instance), queues::logins(desired));
    let spec = ServerSpec { databases: &databases, logins: &logins, recorded: &recorded };
    let observed = match server.observe(&spec, &passwords(stored.instance)).await {
        Ok(observed) => observed,
        Err(failures) => return Ok((BTreeSet::new(), raised(failures).into_iter().collect())),
    };
    let (work, unread) = queues::review(&server, (desired, &recorded), stored.instance, &observed, activity).await?;
    let logins = logins.iter().cloned().chain(queues::retained_logins(&work, &observed)).collect::<Vec<_>>();
    let spec = ServerSpec { logins: &logins, ..spec };
    let (plan, failed) = match server.plan(&spec, &observed).await {
        Ok(planned) => planned,
        Err(refusals) => return Ok((BTreeSet::new(), vec![refused(&refusals, stored.name, desired).into()])),
    };
    let plan = plan.without(&spec, |database| unread.contains_key(database));
    before(&plan.created()).await?;
    let queues = async |administered: &Server<'_>, is_ready: &(dyn Fn(ChangeTarget<'_>) -> bool + Sync)| {
        let ready = work.iter().filter(|(database, _)| !failed.contains_key(**database) && is_ready(ChangeTarget::Database(database)));
        let applying = stream::iter(ready).map(async |(database, queued)| queues::apply(administered, database, queued, is_ready).await).buffered(administered.concurrency.get());
        applying.filter_map(async |outcome| outcome.err()).collect::<Vec<_>>().await
    };
    let (created, unapplied) = server.apply(&plan, &|role| stored.instance.share_secret(role, Generated::Password), queues).await;
    Ok((created, failed.into_values().map(DriverError::from).chain(unread.into_values()).chain(unapplied).collect()))
}
