use core::num::NonZero;
use std::collections::{BTreeMap, BTreeSet};

use futures::{StreamExt, stream};
use nonempty_collections::{NEVec, NonEmptyIterator};
use secrecy::SecretString;
use strum::VariantArray;
use zirbana::errors::Site;
use zirbana::names::Name;
use zirbana::reference::{Address, Segment};
use zirbana::resource::postgres::{Extension, Limits, Setting};
use zirbana_placement::PlanError;
use zirbana_placement::catalog::Generated;
use zirbana_placement::postgres::{EngineRole, POOLER_PORT, PORT, engine_role, image, parameters};
use zirbana_postgres::databases::{ChangeTarget, DatabaseRefusal, ServerSpec};
use zirbana_postgres::docker::{Configuration, Container};
use zirbana_postgres::installation::{Installation, InvalidSettings};
use zirbana_postgres::roles::RoleNames;
use zirbana_postgres::{DatabaseSpec, Endpoints, PostgresError, Server};
use zirbana_registry::PinnedImage;

use self::queues::{QueueRequest, SCHEMA};
use self::schemas::SchemaInput;
use super::ServiceTarget;
use crate::containers::pinned;
use crate::record::{Instance, InstanceRecord};
use crate::{DeploymentError, RecordError};

// --- [MODULES] -------------------------------------------------------------------------

pub(crate) mod queues;
pub(crate) mod schemas;

// --- [VALUES] --------------------------------------------------------------------------

const OWNER: &str = "zirbana";

pub(crate) const RESERVED_SCHEMAS: &[&str] = &[SCHEMA];

// --- [TYPES] ---------------------------------------------------------------------------

#[derive(Debug)]
pub(crate) struct DatabaseRequest<'request> {
    pub(crate) owner: &'request Address,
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
    pub(crate) fn new((owner, native_name): (&'request Address, &'request str), (extensions, settings): (&BTreeSet<Extension>, &BTreeMap<String, Setting>), limits: Limits, replicas: usize) -> Self {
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
        Ok(Self { image: pinned(&image(installation)), settings: parameters(installation, settings)?, memory })
    }

    pub(crate) const fn configuration(&self) -> Configuration<'_> { Configuration { image: &self.image, settings: &self.settings, memory: self.memory } }
}

impl<'target> ServiceTarget<'target> {
    pub(crate) fn postgres(self) -> Result<Server<'target>, RecordError> {
        let Self { docker, project, stored, bound } = self;
        let container = Some(Container { docker, project, name: stored.name.as_ref() });
        Ok(Server { system: stored.instance.system_identifier, ..server(Endpoints { container, ..endpoints(stored)? }, bound) })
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
        let owner = desired.iter().find(|request| request.native_name == database).map(|request| request.owner.clone());
        Site::from(owner.unwrap_or_else(|| Segment::Instance(instance.clone()).into())).keys(&["postgres", field]).refuse(reason)
    });
    PlanError::Refused(refusals.collect())
}

// --- [RECONCILIATION]

pub(super) async fn reconcile(
    target: ServiceTarget<'_>,
    desired: &[DatabaseRequest<'_>],
    draining: &BTreeSet<String>,
    before: impl AsyncFnOnce(&BTreeSet<String>) -> Result<(), DeploymentError>,
) -> Result<(BTreeSet<String>, Vec<(Option<String>, DeploymentError)>), DeploymentError> {
    let ServiceTarget { stored, .. } = target;
    let server = target.postgres()?;
    let databases = desired.iter().map(DatabaseRequest::spec).collect::<Vec<_>>();
    let (recorded, logins) = (recorded_roles(desired, stored.instance), queues::logins(desired));
    let spec = ServerSpec { databases: &databases, logins: &logins, recorded: &recorded };
    let observed = match server.observe(&spec, &passwords(stored.instance)).await {
        Ok(observed) => observed,
        Err(failures) => return Ok((BTreeSet::new(), vec![(None, failures.into())])),
    };
    let (work, unread) = queues::review(&server, (desired, &recorded), stored.instance, &observed, draining).await;
    let logins = logins.iter().cloned().chain(queues::retained_logins(&work, &observed)).collect::<Vec<_>>();
    let spec = ServerSpec { logins: &logins, ..spec };
    let (plan, failed) = match server.plan(&spec, &observed).await {
        Ok(planned) => planned,
        Err(refusals) => return Ok((BTreeSet::new(), vec![(None, refused(&refusals, stored.name, desired).into())])),
    };
    let plan = plan.without(&spec, |database| unread.contains_key(database));
    before(&plan.created()).await?;
    let queues = async |is_ready: &(dyn Fn(ChangeTarget<'_>) -> bool + Sync)| {
        let ready = work.iter().filter(|(database, _)| !failed.contains_key(**database) && is_ready(ChangeTarget::Database(database)));
        let applying = stream::iter(ready).map(async |(database, queued)| queues::apply(&server, database, queued, is_ready).await).buffered(server.concurrency.get());
        applying.filter_map(async |outcome| outcome.err()).collect::<Vec<_>>().await
    };
    let (created, unapplied) = server.apply(&plan, &|role| stored.instance.share_secret(role, Generated::Password), queues).await;
    let failed = failed.into_iter().map(|(database, error)| (Some(database), error.into()));
    let unread = unread.into_iter().map(|(database, error)| (Some(database.to_owned()), error));
    Ok((created, failed.chain(unread).chain(unapplied.into_iter().map(|error| (concerned(&error), error))).collect()))
}

fn concerned(error: &DeploymentError) -> Option<String> {
    match error {
        DeploymentError::Queues { database, .. } | DeploymentError::Postgres(PostgresError::SchemaApply { database, .. }) => Some(database.clone()),
        _ => None,
    }
}
