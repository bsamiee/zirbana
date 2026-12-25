use core::num::NonZero;
use std::collections::{BTreeMap, BTreeSet};
use std::sync::nonpoison::Mutex;

use futures::{StreamExt, stream};
use itertools::Itertools;
use nonempty_collections::{IntoNonEmptyIterator, NEVec, NonEmptyIterator};
use secrecy::SecretString;
use serde_json::{Value, json};
use strum::VariantArray;
use zirbana::errors::Site;
use zirbana::names::Name;
use zirbana::quantities::Size;
use zirbana::reference::{Address, Origin, Segment};
use zirbana::resource::postgres::{Extension, Limits, Percent, Setting};
use zirbana_placement::catalog::Generated;
use zirbana_placement::postgres::{EngineRole, engine_role, image};
use zirbana_placement::services::{self as placed, Share, ShareKind};
use zirbana_postgres::databases::{Acquisition, DatabaseRefusal, DeclaredSchema, Effect, LiveState, Refusal, SchemaState, ServerPlan, ServerSpec};
use zirbana_postgres::docker::{Configuration, Container};
use zirbana_postgres::hazards::HazardKind;
use zirbana_postgres::installation::{Installation, InvalidSettings, POOLER_PORT, PORT, RoleNames};
use zirbana_postgres::roles::RoleChange;
use zirbana_postgres::roles::connection_limits::ConnectionLimits;
use zirbana_postgres::schema::Comparison;
use zirbana_postgres::schema::changes::{Lock, Work};
use zirbana_postgres::{DatabaseChange, DatabaseSpec, Endpoints, PostgresError, Server};
use zirbana_provisioning::graph::{DataEffect, Interruption};
use zirbana_registry::PinnedImage;

use self::indexes::OutdatedIndexes;
use self::queues::{QueueRequest, SCHEMA};
use self::schemas::{SchemaInput, SchemaInputs};
use super::ServiceTarget;
use crate::changes::{Live, Standing};
use crate::containers::pinned;
use crate::record::{Instance, InstanceRecord};
use crate::state::Snapshot;
use crate::worker::Transfers;
use crate::{DeploymentError, RecordError};

// --- [MODULES] -------------------------------------------------------------------------

pub(crate) mod indexes;
pub(crate) mod queues;
pub(crate) mod schemas;

// --- [VALUES] --------------------------------------------------------------------------

pub(crate) const RESERVED_SCHEMAS: &[&str] = &[SCHEMA];

// --- [TYPES] ---------------------------------------------------------------------------

#[derive(Debug)]
pub(crate) struct DatabaseRequest<'request> {
    pub(crate) share: &'request Share,
    pub(crate) roles: RoleNames,
    pub(crate) extensions: BTreeMap<String, Option<String>>,
    pub(crate) settings: BTreeMap<String, String>,
    pub(crate) limits: Limits,
    pub(crate) surge: usize,
    pub(crate) is_selected: bool,
    pub(crate) schema: Option<&'request SchemaInput>,
    pub(crate) queues: &'request QueueRequest,
}

impl<'request> DatabaseRequest<'request> {
    pub(crate) fn new(share: &'request Share, state: &Snapshot) -> Option<Self> {
        const NO_QUEUES: &QueueRequest = &QueueRequest { definitions: Vec::new(), producers: BTreeMap::new() };
        let ShareKind::Database { extensions, settings, limits, .. } = &share.kind else { return None };
        let standing = state.record(&share.owner).and_then(|record| record.standing.as_ref()?.work.get("replicas")?.as_u64());
        Some(Self {
            share,
            roles: role_names(&share.native_name),
            extensions: requested_extensions(extensions),
            settings: written(settings),
            limits: *limits,
            surge: share.replicas.max(standing.and_then(|copies| copies.try_into().ok()).unwrap_or_default()),
            is_selected: true,
            schema: None,
            queues: NO_QUEUES,
        })
    }

    pub(crate) fn spec(&self) -> DatabaseSpec<'_> {
        let Limits { reserved_connections, temp_file_percent } = self.limits;
        DatabaseSpec {
            name: self.share.object(),
            acquisition: match self.share.origin {
                Origin::Create => Acquisition::Create,
                Origin::Adopt(_) => Acquisition::Adopt,
                Origin::Existing(_) => Acquisition::Read,
            },
            roles: &self.roles,
            extensions: &self.extensions,
            settings: &self.settings,
            schema: self.schema.map(SchemaInput::desired),
            replicas: self.share.replicas,
            surge: self.surge,
            reserved_connections,
            temp_file_percent: temp_file_percent.map(Percent::get),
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
    pub(crate) fn new(installation: &Installation, settings: &BTreeMap<String, Setting>, memory: Option<Size>) -> Result<Self, InvalidSettings> {
        Ok(Self { image: pinned(&image(installation)), settings: installation.parameters(settings)?, memory: memory.map(|Size(bytes)| bytes) })
    }

    pub(crate) const fn configuration(&self) -> Configuration<'_> { Configuration { image: &self.image, settings: &self.settings, memory: self.memory } }
}

impl<'target> ServiceTarget<'target> {
    pub(crate) fn postgres(self) -> Result<Server<'target>, RecordError> {
        let Self { docker, project, stored, bound } = self;
        let container = Some(Container { docker, project, name: stored.name.as_ref() });
        let endpoints = Endpoints { container, server: stored.port(PORT)?, pooler: Some(stored.port(POOLER_PORT)?), password: stored.secret(Generated::Password)?, .. };
        Ok(Server { system: stored.instance.system_identifier, ..server(endpoints, bound) })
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

pub(crate) const fn server(endpoints: Endpoints<'_>, concurrency: NonZero<usize>) -> Server<'_> { Server { endpoints, owner: "zirbana", reserved_schemas: RESERVED_SCHEMAS, concurrency, .. } }

pub(crate) fn recorded_roles(desired: &[DatabaseRequest<'_>], record: &Instance) -> Vec<(String, RoleNames)> {
    let recorded = record.shares.keys().map(|login| (login.as_str(), login.as_str()));
    let logins = recorded.chain(desired.iter().map(|request| (request.roles.writer.as_str(), request.share.object()))).collect::<BTreeMap<_, _>>();
    let generated = logins.keys().flat_map(|login| EngineRole::VARIANTS.iter().map(move |&role| engine_role(login, role))).collect::<BTreeSet<_>>();
    logins.into_iter().filter(|(login, _)| !generated.contains(*login)).map(|(login, database)| (database.to_owned(), role_names(login))).collect()
}

pub(crate) fn passwords(record: &Instance) -> BTreeMap<String, &SecretString> {
    record.shares.keys().filter_map(|role| Some((role.clone(), record.share_secret(role, Generated::Password)?))).collect()
}

fn refused(failure: PostgresError, instance: &Name, owner: Option<&Address>) -> DeploymentError {
    let at = |field: &str| Site::from(owner.cloned().unwrap_or_else(|| Segment::Instance(instance.clone()).into())).keys(&["postgres", field]);
    match failure {
        PostgresError::Independent(failures) => failures.into_nonempty_iter().map(|cause| refused(cause, instance, owner)).collect::<NEVec<_>>().into(),
        PostgresError::Database(DatabaseRefusal { reason: Refusal::Connections { available }, .. }) =>
            at("limits").refuse(format!("`{instance}` leaves {available} connections to every replica of it")).into(),
        PostgresError::Database(refusal @ DatabaseRefusal { reason: Refusal::SchemaManagement | Refusal::SchemaChanged { .. }, .. }) => at("structure").refuse(refusal.to_string()).into(),
        PostgresError::Database(DatabaseRefusal { reason: Refusal::SchemaFile { path }, .. }) =>
            at("structure").refuse(format!("`{}` is no `.sql` file at the top of the folder, and nothing else runs", path.display())).into(),
        PostgresError::Database(DatabaseRefusal { reason: Refusal::SchemaStatement { path, statement, effect }, .. }) => {
            let instead = match effect {
                Effect::Rows => "changes rows, where a schema has none. Run it from a process whose `run` is `release` or `seed`",
                Effect::Privileges => "changes privileges, where the roles of the database get theirs from Zirbana",
                Effect::Settings => "changes settings, where those of the database stand in its `settings`",
            };
            at("structure").refuse(format!("`{statement}` in `{}` {instead}", path.display())).into()
        }
        failure => failure.into(),
    }
}

// --- [REVIEW]

#[derive(Default)]
pub(crate) struct Review {
    pub(crate) observed: LiveState,
    pub(crate) live: BTreeMap<Address, Live>,
    pub(crate) outdated_indexes: BTreeMap<String, OutdatedIndexes>,
    pub(crate) failures: Vec<(Address, DeploymentError)>,
}

pub(crate) enum Reached<'target> {
    New,
    Serving(ServiceTarget<'target>),
    Silent(&'static str),
}

impl Review {
    pub(crate) async fn of<P>(
        instance: &placed::Instance<P>,
        (inputs, state): (&SchemaInputs, &Snapshot),
        is_compatible: bool,
        includes: impl Fn(&Address) -> bool,
        reached: Reached<'_>,
    ) -> Result<Self, DeploymentError> {
        let requests = instance.shares.iter().filter(|share| includes(&share.owner)).filter_map(|share| {
            let request = DatabaseRequest::new(share, state)?;
            let schema = match &share.kind {
                ShareKind::Database { structure: Some(structure), .. } => Some(inputs.get(instance.name(), &share.owner, structure)?),
                _ => None,
            };
            Some(DatabaseRequest { extensions: if is_compatible { request.extensions } else { BTreeMap::new() }, schema, ..request })
        });
        let requests = requests.collect::<Vec<_>>();
        let silent = match reached {
            Reached::Serving(target) => return Box::pin(review(target, &requests)).await,
            Reached::Silent(reason) => Some(reason),
            Reached::New => None,
        };
        let live = requests.iter().map(|request| (request.share.owner.clone(), silent.map_or_else(|| request.absent(), Live::unread)));
        Ok(Self { live: live.collect(), ..Self::default() })
    }
}

async fn review(target: ServiceTarget<'_>, requests: &[DatabaseRequest<'_>]) -> Result<Review, DeploymentError> {
    let ServiceTarget { stored, .. } = target;
    let server = target.postgres()?;
    let server = Server { endpoints: Endpoints { pooler: None, ..server.endpoints }, ..server };
    let databases = requests.iter().map(DatabaseRequest::spec).collect::<Vec<_>>();
    let recorded = recorded_roles(requests, stored.instance);
    let spec = ServerSpec { databases: &databases, logins: &[], recorded: &recorded };
    let (observed, unread) = server.observe(&spec, &passwords(stored.instance)).await?;
    let (plan, failed) = server.plan(&spec, &observed, unread).await;
    let read = requests.iter().filter(|request| !failed.contains_key(request.share.object()));
    let unserved = ConnectionLimits::divide(&spec, &observed, server.concurrency).unserved;
    let enough = (!unserved.is_empty()).then(|| spec.connections_for_release(&observed, server.concurrency)).flatten();
    let live = read.map(|request| (request.share.owner.clone(), request.live(&plan, &observed, (&unserved, enough)))).collect();
    let owned = requests.iter().filter(|request| !request.share.is_read()).map(|request| request.share.object()).unique();
    let extended = owned.filter(|database| observed.databases.get(*database).is_some_and(|held| !held.extensions.is_empty()));
    let inspected = stream::iter(extended).map(async |database| {
        let updates = observed.extension_changes.get(database).map_or(&[][..], Vec::as_slice);
        let outdated = OutdatedIndexes::read(&server, database, updates).await;
        outdated.map(|outdated| Some((database.to_owned(), outdated?))).map_err(|failure| (database.to_owned(), failure))
    });
    let (outdated, uninspected): (Vec<_>, Vec<_>) = inspected.buffered(server.concurrency.get()).collect::<Vec<_>>().await.into_iter().partition_result();
    let failures = failed.into_iter().chain(uninspected).filter_map(|(database, failure)| {
        let app = &requests.iter().find(|request| request.share.object() == database)?.share.owner;
        Some((app.clone(), refused(failure, stored.name, Some(app))))
    });
    Ok(Review { observed, live, outdated_indexes: outdated.into_iter().flatten().collect(), failures: failures.collect() })
}

impl DatabaseRequest<'_> {
    fn absent(&self) -> Live { Live::ordered(self.schema.map_or(Value::Null, SchemaInput::first)) }

    fn live(&self, plan: &ServerPlan, observed: &LiveState, (unserved, enough): (&BTreeMap<&str, u64>, Option<u32>)) -> Live {
        let name = self.share.object();
        let concerns = |change: &DatabaseChange| match change {
            DatabaseChange::GrantAccess { roles } => *roles == self.roles,
            _ => !self.share.is_read(),
        };
        let changes = plan.databases.get(name).into_iter().flatten().filter(|change| concerns(change)).collect::<Vec<_>>();
        if changes.iter().any(|change| matches!(change, DatabaseChange::Create { .. })) {
            return self.absent();
        }
        let compared = changes.iter().find_map(|change| if let DatabaseChange::ApplySchema(DeclaredSchema { compared: Some(compared), .. }) = change { Some(compared.as_deref()) } else { None });
        let compared = compared.filter(|compared| !compared.is_ok_and(|compared| compared.changes.is_empty()));
        let differs = changes.iter().filter_map(|change| match change {
            DatabaseChange::AlterOwner { .. } => Some("owner"),
            DatabaseChange::Configure { .. } => Some("settings"),
            DatabaseChange::GrantAccess { .. } | DatabaseChange::GrantPrivileges { .. } => Some("privileges"),
            DatabaseChange::RefreshCollation => Some("collation"),
            DatabaseChange::UpdateExtensions { .. } => Some("extensions"),
            DatabaseChange::ApplySchema(_) => compared.and_then(Result::ok).map(|_| "schema"),
            _ => None,
        });
        let is_upgraded = observed.extension_changes.get(name).into_iter().flatten().any(|change| change.installed.is_some());
        let waiting = |lock: &Lock| if lock.reads && lock.work != Work::Definition { Interruption::Service } else { Interruption::Queries };
        let (interruption, data, stated) = match compared {
            None => (Interruption::None, DataEffect::Retained, Value::Null),
            Some(Err(reason)) => {
                let may_lose = self.schema.is_some_and(SchemaInput::may_lose);
                (Interruption::Unknown, if may_lose { DataEffect::Unknown } else { DataEffect::Retained }, json!({ "schema": { "unresolved": reason } }))
            }
            Some(Ok(Comparison { changes: planned, locks, .. })) => {
                let interruption = locks.as_ref().map_or(Interruption::Unknown, |locks| locks.iter().map(waiting).max().unwrap_or(Interruption::None));
                let is_rewritten = locks.iter().flatten().any(|lock| lock.work == Work::Rewrite);
                let losing = planned.hazards.iter().filter(|hazard| hazard.kind != HazardKind::ExposeRows);
                let data = match losing.map(|hazard| !matches!(hazard.kind, HazardKind::AlterColumnType | HazardKind::RestartSequence)).max() {
                    Some(true) => DataEffect::Deleted,
                    None if !is_rewritten => DataEffect::Retained,
                    Some(false) | None => DataEffect::Rewritten,
                };
                let locks = locks.as_ref().map_or_else(|reason| json!({ "unresolved": reason }), |locks| locks.iter().map(ToString::to_string).collect());
                let hazards = planned.hazards.iter().map(ToString::to_string).collect::<Vec<_>>();
                (interruption, data, json!({ "schema": { "statements": planned.statements().collect::<Vec<_>>(), "hazards": hazards, "locks": locks } }))
            }
        };
        let is_first = self.share.origin == Origin::Create
            && match observed.databases.get(name).map(|held| &held.schema) {
                Some(SchemaState::Empty) => compared.is_some(),
                Some(SchemaState::Pending) => compared.is_some_and(|compared| compared.is_ok_and(|compared| compared.changes.hazards.is_empty())),
                _ => false,
            };
        let schema = if is_first { self.schema.map_or(Value::Null, SchemaInput::first) } else { stated };
        let crowded = self.roles.runtime().into_iter().filter_map(|login| Some(format!("{} new copies find no direct connection as `{login}`", unserved.get(login)?))).collect::<Vec<_>>();
        let raised = enough.map(|enough| format!("`max_connections` of {enough} gives every copy its own"));
        let crowded = (!crowded.is_empty()).then(|| ("release".to_owned(), crowded.into_iter().chain(raised).collect()));
        let shown = match (schema, crowded) {
            (schema, None) => schema,
            (Value::Object(schema), crowded) => schema.into_iter().chain(crowded).collect(),
            (_, crowded) => crowded.into_iter().collect(),
        };
        Live { standing: Standing::Differs(differs.map(str::to_owned).collect()), effects: (if is_upgraded { Interruption::Unknown } else { interruption }, data), shown }
    }
}

// --- [RECONCILIATION]

pub(crate) struct Reconciled {
    pub(crate) leaves_databases: bool = false,
    pub(crate) failures: Vec<DeploymentError>,
}

pub(crate) async fn reconcile(
    server: &Server<'_>,
    stored: InstanceRecord<'_>,
    desired: &[DatabaseRequest<'_>],
    (transfers, retires): (&Transfers, bool),
    created: impl AsyncFnOnce(&BTreeSet<&Address>) -> Result<(), DeploymentError>,
    opened: impl AsyncFn(&DatabaseRequest<'_>, Option<u64>) -> Result<(), DeploymentError>,
    settled: impl Fn(&Address, Result<(), DeploymentError>),
) -> Result<Reconciled, DeploymentError> {
    let databases = desired.iter().map(DatabaseRequest::spec).collect::<Vec<_>>();
    let recorded = recorded_roles(desired, stored.instance);
    let declared = queues::logins(desired, &BTreeMap::new(), transfers);
    let spec = ServerSpec { databases: &databases, logins: &declared, recorded: &recorded };
    let (observed, unread) = server.observe(&spec, &passwords(stored.instance)).await?;
    let (work, unreviewed) = queues::review(server, (desired, &recorded), stored.instance, &observed, transfers).await;
    let logins = queues::logins(desired, &work, transfers);
    let spec = ServerSpec { logins: &logins, ..spec };
    let (plan, unplanned) = server.plan(&spec, &observed, unread).await;
    let sharing = desired.iter().into_group_map_by(|request| request.share.object());
    let is_selected = |database: &str| sharing.get(database).is_none_or(|requests| requests.iter().any(|request| request.is_selected));
    let unplanned = unplanned.into_iter().map(|(database, failure)| {
        let first = sharing.get(database.as_str()).and_then(|requests| requests.first());
        let failure = refused(failure, stored.name, first.map(|request| &request.share.owner));
        (database, failure)
    });
    let failed = unreviewed.into_iter().map(|(database, failure)| (database.to_owned(), failure)).chain(unplanned);
    let failed = failed.filter(|(database, _)| is_selected(database)).collect::<BTreeMap<_, _>>();
    let mut plan = plan.without(&spec, |database| failed.contains_key(database)).of(&spec, is_selected);
    let is_postponed = |change: &mut RoleChange| !retires && matches!(change, RoleChange::LeaveDatabases(_));
    let postponed = plan.roles.values_mut().map(|changes| changes.extract_if(.., is_postponed).count()).sum::<usize>();
    let making = plan.created().collect::<BTreeSet<_>>();
    created(&desired.iter().filter(|request| making.contains(request.share.object())).map(|request| &request.share.owner).collect()).await?;
    let ready = sharing.keys().chain(work.keys()).copied().filter(|database| is_selected(database) && !failed.contains_key(*database)).collect::<BTreeSet<_>>();
    let undeclared = Mutex::new(Vec::new());
    let finish = |database: &str, result: Result<(), DeploymentError>| {
        let mut owners = sharing.get(database).into_iter().flatten().filter(|request| request.is_selected).map(|request| &request.share.owner);
        match owners.next() {
            Some(first) => {
                let unfinished = |_: &DeploymentError| DeploymentError::Resource { address: Box::new(first.clone()), reason: format!("did not finish, and both use database `{database}`") };
                owners.for_each(|owner| settled(owner, result.as_ref().copied().map_err(unfinished)));
                settled(first, result);
            }
            None => undeclared.lock().extend(result.err()),
        }
    };
    failed.into_iter().for_each(|(database, failure)| finish(&database, Err(failure)));
    let pooled = ConnectionLimits::divide(&spec, &observed, server.concurrency).pooled;
    let attached = async |database: &str, is_ready: &(dyn Fn(&str) -> bool + Sync)| {
        if let Some(queued) = work.get(database) {
            queues::apply(server, database, queued, is_ready).await?;
        }
        for request in sharing.get(database).into_iter().flatten() {
            opened(request, pooled.get(request.roles.writer.as_str()).copied()).await?;
        }
        Ok(())
    };
    let left = server.apply(&plan, &ready, &|role| stored.instance.share_secret(role, Generated::Password), attached, async |database: &str, result| finish(database, result)).await;
    Ok(Reconciled { leaves_databases: postponed > 0, failures: left.into_iter().chain(undeclared.into_inner()).collect() })
}
