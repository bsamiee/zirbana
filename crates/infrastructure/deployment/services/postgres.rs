use core::num::NonZero;
use std::collections::{BTreeMap, BTreeSet};
use std::sync::nonpoison::Mutex;

use futures::{StreamExt, stream};
use itertools::Itertools;
use nonempty_collections::{IntoNonEmptyIterator, NEVec, NonEmptyIterator};
use secrecy::SecretString;
use serde_json::{Value, json};
use strum::VariantArray;
use zirbana::reference::{Address, Origin, Segment};
use zirbana::resource::postgres::{Extension, Limits, Percent};
use zirbana::values::SettingValue;
use zirbana::{errors::Site, names::Name, quantities::Size};
use zirbana_placement::catalog::Generated;
use zirbana_placement::postgres::{EngineRole, engine_role, image};
use zirbana_placement::services::{self, Share, ShareKind};
use zirbana_postgres::databases::{Acquisition, DatabaseRefusal, DeclaredSchema, Effect, LiveState, Refusal, SchemaState, ServerPlan, ServerSpec};
use zirbana_postgres::docker::{Configuration, Container};
use zirbana_postgres::hazards::HazardKind;
use zirbana_postgres::installation::{ADMINISTRATOR, Installation, InvalidSettings, POOLER_PORT, PORT, RoleNames};
use zirbana_postgres::schema::changes::{Lock, Work};
use zirbana_postgres::{DatabaseChange, DatabaseSpec, Endpoints, PostgresError, Server};
use zirbana_postgres::{
    roles::{RoleChange, RoleState, connection_limits::ConnectionLimits},
    schema::Comparison,
    schema::Reviewed,
};
use zirbana_provisioning::graph::{DataEffect, Interruption};

use self::indexes::OutdatedIndexes;
use self::queues::{QueueRequest, SCHEMA};
use self::schemas::{SchemaInput, SchemaInputs};
use super::ServiceTarget;
use crate::changes::{ObservedState, ResourceObservation};
use crate::containers::pinned;
use crate::drift::{Field, Reading};
use crate::record::{Authority, Instance, InstanceRecord};
use crate::{DeploymentError, RecordError, state::Snapshot, worker::Transfers};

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

impl<'target> ServiceTarget<'target> {
    pub(crate) fn postgres(self) -> Result<Server<'target>, RecordError> {
        let Self { docker, project, stored, bound } = self;
        let container = Some(Container { docker, project, name: stored.name.as_ref() });
        let (administrator, password) = stored.administrator(ADMINISTRATOR)?;
        let former_administrator = stored.instance.credentials.former_administrator.as_ref().and_then(Authority::login);
        let endpoints = Endpoints { container, server: stored.port(PORT)?, pooler: stored.instance.ports.get(&POOLER_PORT).copied(), administrator, password, former_administrator, .. };
        Ok(Server { system: stored.instance.system_identifier, ..server(endpoints, bound) })
    }
}

// --- [OPERATIONS] ----------------------------------------------------------------------

// --- [REQUESTS]

pub(crate) fn role_names(database: &str) -> RoleNames { RoleNames { additional: vec![engine_role(database, EngineRole::Mover)], ..RoleNames::derived(database) } }

pub(crate) fn requested_extensions(declared: &BTreeSet<Extension>) -> BTreeMap<String, Option<String>> {
    declared.iter().map(|extension| (extension.name().to_owned(), extension.version().map(str::to_owned))).collect()
}

pub(crate) fn written(settings: &BTreeMap<String, SettingValue>) -> BTreeMap<String, String> { settings.iter().map(|(name, value)| (name.to_ascii_lowercase(), value.to_string())).collect() }

pub(crate) fn configuration(installation: &Installation, settings: &BTreeMap<String, SettingValue>, memory: Option<Size>) -> Result<Configuration, InvalidSettings> {
    Ok(Configuration { image: pinned(&image(installation)), settings: installation.parameters(settings)?, memory: memory.map(|Size(bytes)| bytes) })
}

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
        PostgresError::Database(refusal @ DatabaseRefusal { reason: Refusal::SchemaManagement | Refusal::SchemaChanged { .. } | Refusal::CatalogChanged { .. }, .. }) =>
            at("structure").refuse(refusal.to_string()).into(),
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
    pub(crate) live: BTreeMap<Address, ResourceObservation>,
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
        instance: &services::Instance<P>,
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
            Reached::Serving(target) => return Box::pin(review(target, &requests, state, is_compatible)).await,
            Reached::Silent(reason) => Some(reason),
            Reached::New => None,
        };
        let live = requests.iter().map(|request| (request.share.owner.clone(), silent.map_or_else(|| request.absent(), ResourceObservation::unread)));
        Ok(Self { live: live.collect(), ..Self::default() })
    }
}

async fn review(target: ServiceTarget<'_>, requests: &[DatabaseRequest<'_>], state: &Snapshot, is_compatible: bool) -> Result<Review, DeploymentError> {
    let ServiceTarget { stored, .. } = target;
    let server = target.postgres()?;
    let server = Server { endpoints: Endpoints { pooler: None, ..server.endpoints }, ..server };
    let mut databases = requests.iter().map(DatabaseRequest::spec).collect::<Vec<_>>();
    let recorded = recorded_roles(requests, stored.instance);
    let observation = ServerSpec { databases: &databases, logins: &[], recorded: &recorded };
    let (observed, unread) = server.observe(&observation, &passwords(stored.instance)).await?;
    let deferred = |request: &DatabaseRequest<'_>| !is_compatible && matches!(request.schema, Some(SchemaInput::Captured(_))) && !observed.databases.contains_key(request.share.object());
    databases.iter_mut().zip(requests).filter(|(_, request)| deferred(request)).for_each(|(database, _)| database.schema = None);
    let spec = ServerSpec { databases: &databases, logins: &[], recorded: &recorded };
    let (plan, failed) = server.plan(&spec, &observed, unread).await;
    let read = requests.iter().filter(|request| !failed.contains_key(request.share.object()));
    let unserved = ConnectionLimits::divide(&spec, &observed, server.concurrency).unserved;
    let enough = (!unserved.is_empty()).then(|| spec.connections_for_release(&observed, server.concurrency)).flatten();
    let live = read
        .map(|request| {
            let mut live = if deferred(request) {
                ResourceObservation::absent(json!({ "schema": { "first": request.schema.and_then(SchemaInput::files), "unresolved": "the selected PostgreSQL image is not running" } }))
            } else {
                request.live(&plan, &observed, (&unserved, enough), state)
            };
            live.evidence.extend(request.logins(&observed, stored.instance));
            (request.share.owner.clone(), live)
        })
        .collect();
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
    fn absent(&self) -> ResourceObservation { ResourceObservation::absent(self.schema.map_or(Value::Null, SchemaInput::first)) }

    fn live(&self, plan: &ServerPlan, observed: &LiveState, (unserved, enough): (&BTreeMap<&str, u64>, Option<u32>), state: &Snapshot) -> ResourceObservation {
        let name = self.share.object();
        let concerns = |change: &DatabaseChange| match change {
            DatabaseChange::GrantAccess { roles } => *roles == self.roles,
            _ => !self.share.is_read(),
        };
        let changes = plan.databases.get(name).into_iter().flatten().filter(|change| concerns(change));
        let creating = changes.clone().any(|change| matches!(change, DatabaseChange::Create { .. }));
        let compared = changes.clone().find_map(|change| if let DatabaseChange::ApplySchema(DeclaredSchema { compared: Some(compared), .. }) = change { Some(compared.as_deref()) } else { None });
        let settled = !creating && compared.is_some_and(|compared| compared.is_ok_and(|compared| compared.changes.is_empty()));
        let compared = compared.filter(|_| !settled);
        let differs = changes.clone().filter_map(|change| match change {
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
        let held = observed.databases.get(name);
        let is_initial = self.share.origin == Origin::Create && held.is_some_and(|held| matches!(held.schema, SchemaState::Empty | SchemaState::Pending));
        let completed = || {
            let SchemaInput::Captured(input) = self.schema? else { return None };
            let pending = match input.reviewed.as_ref()? {
                Reviewed::Initial | Reviewed::Changes { creating: true, .. } => true,
                Reviewed::Changes { changes: reviewed, .. } => !reviewed.is_empty(),
            };
            (pending && (settled || held?.schema.digest()? == input.declared().digest())).then(|| json!({ "schema": { "settled": true } }))
        };
        let (interruption, data, schema) = match compared {
            None => (Interruption::None, DataEffect::Retained, completed().unwrap_or(Value::Null)),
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
                let locks = locks.as_ref().map_or_else(|reason| json!({ "unresolved": reason }), |locks| json!(locks));
                let first = self
                    .schema
                    .filter(|input| creating || is_initial && matches!(input, SchemaInput::Captured(captured) if matches!(captured.reviewed, Some(Reviewed::Initial))))
                    .and_then(SchemaInput::files);
                let readers = planned.hazards.iter().any(|hazard| hazard.kind == HazardKind::ExposeRows).then(|| self.roles.runtime());
                let schema = json!({ "first": first, "steps": planned.steps, "hazards": planned.hazards, "source": planned.source, "target": planned.target, "locks": locks, "select": readers });
                (interruption, data, json!({ "schema": schema }))
            }
        };
        if creating {
            return ResourceObservation { effects: (interruption, data), ..ResourceObservation::absent(schema) };
        }
        let crowded = self.roles.runtime().into_iter().filter_map(|login| Some(format!("{} new copies find no direct connection as `{login}`", unserved.get(login)?))).collect::<Vec<_>>();
        let raised = enough.map(|enough| format!("`max_connections` of {enough} gives every copy its own"));
        let crowded = (!crowded.is_empty()).then(|| ("release".to_owned(), crowded.into_iter().chain(raised).collect()));
        let retained = matches!(self.schema, Some(SchemaInput::Applied(_)));
        let service = changes.filter_map(|change| match change {
            DatabaseChange::Configure { settings } if retained => Some(("settings".to_owned(), json!(settings))),
            DatabaseChange::UpdateExtensions { extensions, .. } if retained => Some(("extensions".to_owned(), json!(extensions))),
            _ => None,
        });
        let schema = match schema {
            Value::Object(fields) => fields,
            _ => serde_json::Map::new(),
        };
        let fields = schema.into_iter().chain(crowded).chain(service).collect::<serde_json::Map<_, _>>();
        let shown = if fields.is_empty() { Value::Null } else { Value::Object(fields) };
        let mut evidence = held.map_or_default(|found| self.drift(found, state));
        let compared = compared.and_then(Result::ok);
        evidence.extend(compared.and_then(|compared| {
            let before = held.and_then(|held| held.schema_basis.as_ref()).map(|basis| json!(basis)).map_or(Reading::Unknown, Reading::from);
            Field::compared("schema.basis", [json!(compared.declared_basis).into(), before, json!(compared.observed_basis).into()])
        }));
        ResourceObservation { status: ObservedState::Differs(differs.map(str::to_owned).collect()), effects: (if is_upgraded { Interruption::Unknown } else { interruption }, data), shown, evidence }
    }

    fn logins(&self, observed: &LiveState, stored: &Instance) -> impl Iterator<Item = Field> {
        let owner = self.schema.map(|_| self.roles.owner.as_str());
        self.roles.runtime().into_iter().chain(owner).filter(move |role| Some(*role) != observed.administrator.as_deref()).flat_map(move |role| {
            let held = stored.shares.contains_key(role);
            let found = observed.roles.get(role);
            let active = match found.map(|login| login.state) {
                Some(RoleState::Active) => json!(true).into(),
                Some(RoleState::Disabled | RoleState::PasswordMismatch | RoleState::Terminating) => json!(false).into(),
                Some(RoleState::Unmanaged) => Reading::Unknown,
                None => Reading::Absent,
            };
            let compare = |field: &str, expected: Reading, live| {
                let before = if held { expected.clone() } else { Reading::Unknown };
                Field::compared(format!("roles.{role}.{field}"), [expected, before, live])
            };
            let login = compare("active", json!(true).into(), active);
            let restrictions = found.and_then(|found| compare("restrictions", json!([]).into(), json!(found.restrictions).into()));
            login.into_iter().chain(restrictions)
        })
    }

    fn drift(&self, found: &zirbana_postgres::databases::Database, state: &Snapshot) -> Vec<Field> {
        let recorded = state.record(&self.share.owner).and_then(|record| record.standing.as_ref()).map(|request| &request.work);
        let is_managed = !self.share.is_read();
        let read_settings = |work: &Value| work.get("settings").and_then(|value| serde_path_to_error::deserialize::<_, BTreeMap<String, SettingValue>>(value).ok()).map(|settings| written(&settings));
        let held_settings = recorded.and_then(read_settings);
        let settings = found.settings.as_ref().filter(|_| is_managed).into_iter().flat_map(|actual| {
            let actual = if found.settings_drifted { actual } else { &self.settings };
            let known = held_settings.as_ref();
            let fields = self.settings.keys().chain(actual.keys()).chain(known.into_iter().flat_map(BTreeMap::keys)).unique();
            fields.filter_map(move |name| {
                let reading = |value: Option<&String>| value.map(String::as_str).map(Value::from).into();
                let before = known.map_or(Reading::Unknown, |known| reading(known.get(name)));
                Field::compared(format!("settings.{name}"), [reading(self.settings.get(name)), before, reading(actual.get(name))])
            })
        });
        let extensions = recorded.and_then(|work| work.get("extensions")).and_then(|versions| serde_path_to_error::deserialize::<_, BTreeSet<Extension>>(versions).ok());
        let installed = extensions.as_ref().map(requested_extensions);
        let wanted = self.extensions.iter().filter(|_| is_managed).flat_map(|(extension, version)| {
            let previous = installed.as_ref().and_then(|held| held.get(extension));
            let live = found.extensions.get(extension);
            let presence = Field::compared(format!("extensions.{extension}.installed"), [json!(true).into(), previous.map_or(Reading::Unknown, |_| json!(true).into()), json!(live.is_some()).into()]);
            let reading = |release: Option<&String>| release.map(String::as_str).map_or(Reading::Unknown, |text| Value::from(text).into());
            let version = Field::compared(format!("extensions.{extension}.version"), [reading(version.as_ref()), reading(previous.and_then(Option::as_ref)), reading(live)]);
            presence.into_iter().chain(version)
        });
        let owner = is_managed
            .then(|| {
                let before = recorded.and_then(|work| {
                    let roles = role_names(work.get("name")?.as_str()?);
                    Some(json!(roles.database_owner(!work.get("structure")?.is_null())))
                });
                Field::compared("owner", [json!(self.roles.database_owner(self.schema.is_some())).into(), before.map_or(Reading::Unknown, Reading::from), json!(found.owner).into()])
            })
            .flatten();
        let grants =
            Field::compared("writerPrivileges", [json!(true).into(), recorded.map_or(Reading::Unknown, |_| json!(true).into()), json!(found.granted_writers.contains(&self.roles.writer)).into()]);
        settings.chain(wanted).chain(owner).chain(grants).collect()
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
    settled: Option<impl Fn(&Address, Result<(), DeploymentError>)>,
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
    let credentials = &stored.instance.credentials;
    let aliases = || credentials.logins.iter().chain(&credentials.overlapping_logins);
    if let Some(limits) = &mut plan.pooler_limits {
        for (principal, login) in aliases() {
            if let Some(&allowed) = limits.users.get(principal) {
                _ = limits.users.insert(login.user.clone(), allowed);
            }
        }
    }
    let is_postponed = |change: &mut RoleChange| !retires && matches!(change, RoleChange::LeaveDatabases(_));
    let postponed = plan.roles.values_mut().map(|changes| changes.extract_if(.., is_postponed).count()).sum::<usize>();
    let making = plan.created().collect::<BTreeSet<_>>();
    created(&desired.iter().filter(|request| making.contains(request.share.object())).map(|request| &request.share.owner).collect()).await?;
    let ready = sharing.keys().chain(work.keys()).copied().filter(|database| is_selected(database) && !failed.contains_key(*database)).collect::<BTreeSet<_>>();
    let undeclared = Mutex::new(Vec::new());
    let finish = |database: &str, result: Result<(), DeploymentError>| {
        let mut owners = sharing.get(database).into_iter().flatten().filter(|request| request.is_selected).map(|request| &request.share.owner);
        match (owners.next(), &settled) {
            (Some(first), Some(settled)) => {
                let unfinished = |_: &DeploymentError| DeploymentError::Resource { address: Box::new(first.clone()), reason: format!("did not finish, and both use database `{database}`") };
                owners.for_each(|owner| settled(owner, result.as_ref().copied().map_err(unfinished)));
                settled(first, result);
            }
            _ => undeclared.lock().extend(result.err()),
        }
    };
    failed.into_iter().for_each(|(database, failure)| finish(&database, Err(failure)));
    let pooled = ConnectionLimits::divide(&spec, &observed, server.concurrency).pooled;
    let modifying_logins = tokio::sync::Mutex::new(());
    let attached = async |database: &str, is_ready: &(dyn Fn(&str) -> bool + Sync)| {
        if let Some(queued) = work.get(database) {
            queues::apply(server, database, queued, is_ready).await?;
        }
        for (principal, login) in aliases().filter(|(principal, login)| login.object == database && is_ready(principal)) {
            let _changing = modifying_logins.lock().await;
            server.configure_login(principal, &login.user, &login.password).await?;
        }
        for request in sharing.get(database).into_iter().flatten() {
            opened(request, pooled.get(request.roles.writer.as_str()).copied()).await?;
        }
        Ok(())
    };
    let left = server.apply(&plan, &ready, &|role| stored.instance.share_secret(role, Generated::Password), attached, async |database: &str, result| finish(database, result)).await;
    let active = spec.databases.iter().flat_map(|database| database.roles.runtime()).chain(spec.logins.iter().map(|login| login.role)).collect::<BTreeSet<_>>();
    let stale = aliases().filter(|(principal, login)| retires && is_selected(&login.object) && !active.contains(principal.as_str()));
    let stale = stream::iter(stale).map(async |(_, login)| server.remove_login(&login.user).await.map_err(DeploymentError::from));
    let stale = stale.buffered(server.concurrency.get()).collect::<Vec<_>>().await;
    Ok(Reconciled { leaves_databases: postponed > 0, failures: left.into_iter().chain(undeclared.into_inner()).chain(stale.into_iter().filter_map(Result::err)).collect() })
}
