use core::num::NonZero;
use std::collections::{BTreeMap, BTreeSet};
use std::sync::nonpoison::Mutex;

use nonempty_collections::{IntoNonEmptyIterator, NEVec, NonEmptyIterator};
use secrecy::SecretString;
use strum::VariantArray;
use zirbana::errors::Site;
use zirbana::names::Name;
use zirbana::reference::{Address, Origin, Segment};
use zirbana::resource::postgres::{Extension, Limits, Setting};
use zirbana_placement::catalog::Generated;
use zirbana_placement::postgres::{EngineRole, POOLER_PORT, PORT, engine_role, image, parameters};
use zirbana_placement::services::Share;
use zirbana_postgres::databases::{Acquisition, DatabaseRefusal, ServerSpec};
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
    pub(crate) acquisition: Acquisition,
    pub(crate) roles: RoleNames,
    pub(crate) extensions: BTreeMap<String, Option<String>>,
    pub(crate) settings: BTreeMap<String, String>,
    pub(crate) limits: Limits,
    pub(crate) replicas: usize,
    pub(crate) is_selected: bool,
    pub(crate) schema: Option<&'request SchemaInput>,
    pub(crate) queues: &'request QueueRequest,
}

impl<'request> DatabaseRequest<'request> {
    pub(crate) fn new(share: &'request Share, (extensions, settings): (&BTreeSet<Extension>, &BTreeMap<String, Setting>), limits: Limits) -> Self {
        const NO_QUEUES: &QueueRequest = &QueueRequest { definitions: Vec::new(), relay_targets: 0, producers: BTreeMap::new() };
        let (extensions, settings) = (requested_extensions(extensions), written(settings));
        let acquisition = match share.origin {
            Origin::Create => Acquisition::Create,
            Origin::Adopt(_) => Acquisition::Adopt,
            Origin::Existing(_) => Acquisition::Read,
        };
        Self {
            owner: &share.owner,
            native_name: share.object(),
            acquisition,
            roles: role_names(&share.native_name),
            extensions,
            settings,
            limits,
            replicas: share.replicas,
            is_selected: true,
            schema: None,
            queues: NO_QUEUES,
        }
    }

    pub(crate) fn spec(&self) -> DatabaseSpec<'_> {
        let Self { native_name, acquisition, roles, extensions, settings, limits: Limits { reserved_connections, temp_file_percent }, replicas, schema, .. } = self;
        DatabaseSpec {
            name: native_name,
            acquisition: *acquisition,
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
    let logins = desired.iter().map(|request| request.roles.writer.as_str()).chain(record.shares.keys().map(String::as_str)).collect::<BTreeSet<_>>();
    let generated = logins.iter().flat_map(|name| EngineRole::VARIANTS.iter().map(move |&role| engine_role(name, role))).collect::<BTreeSet<_>>();
    let database = |login: &str| desired.iter().find(|request| request.roles.writer == login).map_or(login, |request| request.native_name).to_owned();
    logins.into_iter().filter(|login| !generated.contains(*login)).map(|login| (database(login), role_names(login))).collect()
}

pub(crate) fn passwords(record: &Instance) -> BTreeMap<String, &SecretString> {
    record.shares.keys().filter_map(|role| Some((role.clone(), record.share_secret(role, Generated::Password)?))).collect()
}

fn refused(failure: PostgresError, instance: &Name, owner: Option<&Address>) -> DeploymentError {
    let at = |field: &str| Site::from(owner.cloned().unwrap_or_else(|| Segment::Instance(instance.clone()).into())).keys(&["postgres", field]);
    match failure {
        PostgresError::Independent(failures) => failures.into_nonempty_iter().map(|cause| refused(cause, instance, owner)).collect::<NEVec<_>>().into(),
        PostgresError::Database(DatabaseRefusal::Connections { available, .. }) => at("limits").refuse(format!("`{instance}` leaves {available} connections to every replica of it")).into(),
        PostgresError::Database(DatabaseRefusal::SchemaManagement { .. }) => at("structure").refuse("the database already took another folder").into(),
        PostgresError::Database(DatabaseRefusal::SchemaFile { path, .. }) =>
            at("structure").refuse(format!("`{}` is no `.sql` file at the top of the folder, and nothing else runs", path.display())).into(),
        failure => failure.into(),
    }
}

fn owner<'request>(desired: &[DatabaseRequest<'request>], database: &str) -> Option<&'request Address> { desired.iter().find(|request| request.native_name == database).map(|request| request.owner) }

// --- [RECONCILIATION]

pub(crate) async fn reconcile(
    server: &Server<'_>,
    stored: InstanceRecord<'_>,
    desired: &[DatabaseRequest<'_>],
    draining: Option<&BTreeSet<String>>,
    created: impl AsyncFnOnce(&BTreeSet<&Address>) -> Result<(), DeploymentError>,
    opened: impl AsyncFn(&str, Option<u64>) -> Result<(), DeploymentError>,
    settled: impl Fn(&Address, Result<(), DeploymentError>),
) -> Result<Vec<DeploymentError>, DeploymentError> {
    let databases = desired.iter().map(DatabaseRequest::spec).collect::<Vec<_>>();
    let (recorded, logins) = (recorded_roles(desired, stored.instance), queues::logins(desired));
    let spec = ServerSpec { databases: &databases, logins: &logins, recorded: &recorded };
    let (observed, unread) = server.observe(&spec, &passwords(stored.instance)).await?;
    let (work, unreviewed) = queues::review(server, (desired, &recorded), stored.instance, &observed, draining).await;
    let logins = logins.iter().cloned().chain(queues::retained_logins(&work, &observed)).collect::<Vec<_>>();
    let spec = ServerSpec { logins: &logins, ..spec };
    let (plan, unplanned) = server.plan(&spec, &observed, unread).await;
    let unplanned = unplanned.into_iter().map(|(database, failure)| (refused(failure, stored.name, owner(desired, &database)), database)).map(|(failure, database)| (database, failure));
    let unselected = desired.iter().filter(|request| !request.is_selected).map(|request| request.native_name).collect::<BTreeSet<_>>();
    let failed = unreviewed.into_iter().map(|(database, failure)| (database.to_owned(), failure)).chain(unplanned);
    let failed = failed.filter(|(database, _)| !unselected.contains(database.as_str())).collect::<BTreeMap<_, _>>();
    let plan = plan.without(&spec, |database| failed.contains_key(database)).of(&spec, |database| !unselected.contains(database));
    let making = plan.created();
    created(&desired.iter().filter(|request| making.contains(request.native_name)).map(|request| request.owner).collect()).await?;
    let known = desired.iter().map(|request| request.native_name).chain(work.keys().copied());
    let ready = known.filter(|database| !(failed.contains_key(*database) || unselected.contains(database))).collect::<BTreeSet<_>>();
    let undeclared = Mutex::new(Vec::new());
    let finish = |database: &str, result: Result<(), DeploymentError>| match owner(desired, database) {
        Some(owner) => settled(owner, result),
        None => undeclared.lock().extend(result.err()),
    };
    failed.into_iter().for_each(|(database, failure)| finish(&database, Err(failure)));
    let pooled = spec.pooled_connections(&observed, server.concurrency);
    let attached = async |database: &str, is_ready: &(dyn Fn(&str) -> bool + Sync)| {
        if let Some(queued) = work.get(database) {
            queues::apply(server, database, queued, is_ready).await?;
        }
        opened(database, pooled.get(database).copied()).await
    };
    let left = server.apply(&plan, &ready, &|role| stored.instance.share_secret(role, Generated::Password), attached, async |database: &str, result| finish(database, result)).await;
    Ok(left.into_iter().chain(undeclared.into_inner()).collect())
}
