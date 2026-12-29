use core::num::NonZero;
use std::collections::{BTreeMap, BTreeSet};
use std::sync::nonpoison::Mutex;

use futures::future::join_all;
use futures::{StreamExt, stream};
use itertools::Itertools;
use nonempty_collections::{IntoNonEmptyIterator, NEVec, NonEmptyIterator};
use secrecy::SecretString;
use serde_json::{Value, json};
use zirbana::reference::{Address, Origin, Segment};
use zirbana::resource::postgres::{Extension, Limits, Percent};
use zirbana::values::SettingValue;
use zirbana::{errors::Site, names::Name, quantities::Size};
use zirbana_jobs::postgres::schema::QueueDefinition;
use zirbana_placement::catalog::Generated;
use zirbana_placement::connection::Bindings;
use zirbana_placement::postgres::{EngineRole, engine_role, image};
use zirbana_placement::services::{self, Share, ShareKind};
use zirbana_postgres::databases::{Acquisition, Database, DatabaseRefusal, Effect, LiveState, Refusal, Retirement, SchemaState, ServerPlan, ServerSpec};
use zirbana_postgres::docker::{Configuration, Container, Storage};
use zirbana_postgres::hazards::HazardKind;
use zirbana_postgres::installation::{ADMINISTRATOR, Installation, InvalidSettings, POOLER_PORT, PORT, RoleNames};
use zirbana_postgres::{Connection, DatabaseChange, DatabaseSpec, Demand, Hosting, PostgresError, Server};
use zirbana_postgres::{
    roles::{IssuedLogin, LoginSpec, RoleState, connection_limits::ConnectionLimits},
    schema::Comparison,
    schema::Reviewed,
};
use zirbana_provisioning::graph::{DataEffect, Interruption};

use self::indexes::OutdatedIndexes;
use self::queues::{QueueWork, SCHEMA};
use self::schemas::{CapturedSchema, SchemaInput, SchemaInputs};
use super::{ServiceTarget, ShareRequest};
use crate::changes::comparison::{Field, Reading};
use crate::changes::{ObservedState, ResourceObservation, overlay};
use crate::containers::pinned;
use crate::services::postgres::queues::relays::{Transfers, transfers};
use crate::state::Snapshot;
use crate::state::record::{Authority, Credentials, Instance, InstanceRecord};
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
    pub(crate) queues: &'request [QueueDefinition],
}

impl<'request> DatabaseRequest<'request> {
    pub(crate) fn new(share: &'request Share, state: &Snapshot) -> Option<Self> {
        let ShareKind::Database { extensions, settings, limits, .. } = &share.kind else { return None };
        let standing = state.record(&share.owner).and_then(|record| record.current.as_ref()?.work.get("replicas")?.as_u64());
        Some(Self {
            share,
            roles: role_names(&share.native_name),
            extensions: requested_extensions(extensions),
            settings: written(settings),
            limits: *limits,
            surge: share.replicas.max(standing.and_then(|copies| copies.try_into().ok()).unwrap_or_default()),
            is_selected: true,
            schema: None,
            queues: &[],
        })
    }

    pub(crate) fn spec(&self) -> DatabaseSpec<'_> {
        let Limits { reserved_connections, temp_file_percent } = self.limits;
        DatabaseSpec {
            name: self.share.object(),
            acquisition: match (self.is_selected, &self.share.origin) {
                (false, _) => Acquisition::Retain { schema: matches!(self.share.kind, ShareKind::Database { structure: Some(_), .. }) },
                (true, Origin::Create) => Acquisition::Create,
                (true, Origin::Adopt(_)) => Acquisition::Adopt,
                (true, Origin::Existing(_)) => Acquisition::Read,
            },
            roles: &self.roles,
            extensions: &self.extensions,
            settings: &self.settings,
            schema: self.schema.map(SchemaInput::desired),
            demand: Demand { replicas: self.share.replicas, surge: self.surge, reserved_connections },
            temp_file_percent: temp_file_percent.map(Percent::get),
        }
    }

    fn principals(&self) -> impl Iterator<Item = &str> { self.roles.iter().chain(queues::producers(self.share).map(|sender| sender.role.as_str())) }

    // --- [OBSERVATION]

    fn absent(&self) -> ResourceObservation { ResourceObservation::absent(self.schema.map_or(Value::Null, SchemaInput::first)) }

    // --- [DRIFT]

    fn logins<'held>(&'held self, observed: &'held LiveState, stored: &'held Instance, allocations: &'held BTreeMap<&'held str, i32>) -> impl Iterator<Item = Field> + 'held {
        let principals = self.principals().filter_map(move |role| Some((role, *allocations.get(role)?)));
        let identities = principals.flat_map(move |(role, limit)| {
            let current = stored.credentials.logins.get(role);
            let primary = current.map(|login| (role, "issued", true, observed.issued.get(&login.user), Some(limit)));
            let principal = current.map_or("principal", |_| "standby");
            primary.into_iter().chain([(role, principal, stored.shares.contains_key(role), observed.roles.get(role), None)])
        });
        identities.flat_map(|(role, identity, held, found, limit)| {
            let active = found.map(|login| json!(login.state == RoleState::Active)).into();
            let compare = |field: &str, expected: Reading, live| {
                let before = if held { expected.clone() } else { Reading::Unknown };
                Field::compared(format!("roles.{role}.{identity}.{field}"), [expected, before, live])
            };
            let enabled = compare("active", json!(true).into(), active);
            let connections = limit.zip(found).and_then(|(capacity, login)| compare("connectionLimit", json!(capacity).into(), json!(login.connection_limit).into()));
            let restrictions = found.and_then(|found| compare("restrictions", json!([]).into(), json!(found.restrictions).into()));
            let grants = found.and_then(|found| compare("unexpectedDatabases", json!([]).into(), json!(found.left).into()));
            enabled.into_iter().chain(connections).chain(restrictions).chain(grants)
        })
    }

    fn drift(&self, found: &Database, state: &Snapshot) -> Vec<Field> {
        let recorded = state.record(&self.share.owner).and_then(|record| record.current.as_ref()).map(|request| &request.work);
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

struct DatabaseReview<'run> {
    request: &'run DatabaseRequest<'run>,
    found: Option<&'run Database>,
    changes: Vec<&'run DatabaseChange>,
    comparison: Option<Result<&'run Comparison, &'run String>>,
    is_upgraded: bool,
}

impl<'run> DatabaseReview<'run> {
    fn new(request: &'run DatabaseRequest<'run>, plan: &'run ServerPlan, observed: &'run LiveState) -> Self {
        let name = request.share.object();
        let concerns = |change: &DatabaseChange| match change {
            DatabaseChange::GrantAccess { roles } => *roles == request.roles,
            _ => !request.share.is_read(),
        };
        let changes = plan.databases.get(name).into_iter().flatten().filter(|change| concerns(change)).collect::<Vec<_>>();
        let comparison = changes.iter().find_map(|change| match change {
            DatabaseChange::ApplySchema(schema) => schema.compared.as_ref().map(Result::as_deref),
            _ => None,
        });
        let is_upgraded = observed.extension_changes.get(name).into_iter().flatten().any(|change| change.installed.is_some());
        Self { request, found: observed.databases.get(name), changes, comparison, is_upgraded }
    }

    fn is_created(&self) -> bool { matches!(self.changes.first(), Some(DatabaseChange::Create { .. })) }

    fn differing(&self) -> Option<Result<&'run Comparison, &'run String>> { self.comparison.filter(|compared| self.is_created() || !compared.is_ok_and(|comparison| comparison.changes.is_empty())) }

    fn differs(&self) -> impl Iterator<Item = &'static str> {
        self.changes.iter().filter_map(|change| match change {
            DatabaseChange::AlterOwner { .. } => Some("owner"),
            DatabaseChange::Configure { .. } => Some("settings"),
            DatabaseChange::GrantAccess { .. } | DatabaseChange::GrantPrivileges { .. } => Some("privileges"),
            DatabaseChange::RefreshCollation => Some("collation"),
            DatabaseChange::UpdateExtensions { .. } => Some("extensions"),
            DatabaseChange::ApplySchema(_) => self.differing()?.is_ok().then_some("schema"),
            DatabaseChange::Create { .. } | DatabaseChange::Copy { .. } | DatabaseChange::SetTempFileLimit { .. } => None,
        })
    }

    fn completes_review(&self) -> bool {
        let Some(SchemaInput::Captured(input)) = self.request.schema else { return false };
        let is_pending = input.reviewed.as_ref().is_some_and(|reviewed| match reviewed {
            Reviewed::Initial | Reviewed::Changes { creating: true, .. } => true,
            Reviewed::Changes { changes, .. } => !changes.is_empty(),
        });
        is_pending && (self.comparison.is_some() || self.found.is_some_and(|found| found.schema.digest() == Some(input.declared().digest().as_str())))
    }

    fn schema(&self) -> (Interruption, DataEffect, Option<Value>) {
        let input = self.request.schema;
        match self.differing() {
            None => (Interruption::None, DataEffect::Retained, self.completes_review().then(|| json!({ "settled": true }))),
            Some(Err(reason)) => {
                let data = if input.is_some_and(SchemaInput::may_lose) { DataEffect::Unknown } else { DataEffect::Retained };
                (Interruption::Unknown, data, Some(json!({ "unresolved": reason })))
            }
            Some(Ok(comparison)) => {
                let is_empty = self.found.is_some_and(|found| matches!(found.schema, SchemaState::Empty | SchemaState::Pending));
                let is_reviewed_initial = matches!(input, Some(SchemaInput::Captured(CapturedSchema { reviewed: Some(Reviewed::Initial), .. })));
                let is_first = self.is_created() || self.request.share.origin == Origin::Create && is_empty && is_reviewed_initial;
                let first = input.filter(|_| is_first).and_then(SchemaInput::files);
                let readers = comparison.changes.hazards.iter().any(|hazard| hazard.kind == HazardKind::ExposeRows).then(|| self.request.roles.runtime());
                let (interruption, data, steps) = schemas::effects(comparison);
                (interruption, data, Some(overlay(json!({ "first": first, "select": readers }), steps)))
            }
        }
    }

    fn observation(&self, (unserved, enough): (&BTreeMap<&str, u64>, Option<u32>), state: &Snapshot) -> ResourceObservation {
        let (interruption, data, schema) = self.schema();
        let schema = schema.map(|schema| ("schema".to_owned(), schema));
        let shown = |fields: serde_json::Map<_, _>| if fields.is_empty() { Value::Null } else { Value::Object(fields) };
        if self.is_created() {
            return ResourceObservation { effects: (interruption, data), ..ResourceObservation::absent(shown(schema.into_iter().collect())) };
        }
        let Self { request, found, .. } = *self;
        let crowded = request.roles.runtime().into_iter().filter_map(|login| Some(format!("{} new copies find no direct connection as `{login}`", unserved.get(login)?))).collect::<Vec<_>>();
        let raised = enough.map(|enough| format!("`max_connections` of {enough} gives every copy its own"));
        let crowded = (!crowded.is_empty()).then(|| ("release".to_owned(), crowded.into_iter().chain(raised).collect()));
        let restored = self.changes.iter().filter(|_| matches!(request.schema, Some(SchemaInput::Applied(_)))).filter_map(|change| match change {
            DatabaseChange::Configure { settings } => Some(("settings".to_owned(), json!(settings))),
            DatabaseChange::UpdateExtensions { extensions, .. } => Some(("extensions".to_owned(), json!(extensions))),
            _ => None,
        });
        let basis = self.differing().and_then(Result::ok).and_then(|comparison| {
            let recorded = found.and_then(|found| found.schema_basis.as_ref()).map_or(Reading::Unknown, |basis| json!(basis).into());
            Field::compared("schema.basis", [json!(comparison.declared_basis).into(), recorded, json!(comparison.observed_basis).into()])
        });
        ResourceObservation {
            status: ObservedState::Differs(self.differs().map(str::to_owned).collect()),
            effects: (if self.is_upgraded { Interruption::Unknown } else { interruption }, data),
            shown: shown(schema.into_iter().chain(crowded).chain(restored).collect()),
            evidence: found.map_or_default(|found| request.drift(found, state)).into_iter().chain(basis).collect(),
        }
    }
}

pub(crate) enum Reached<'target> {
    New,
    Serving(ServiceTarget<'target>),
    Silent(&'static str),
}

struct Tenants<'request> {
    databases: Vec<DatabaseSpec<'request>>,
    logins: Vec<LoginSpec<'request>>,
    issued: Vec<IssuedLogin<'request>>,
    credentials: BTreeMap<String, &'request SecretString>,
    recorded: &'request [(String, RoleNames)],
    recorded_logins: Vec<&'request str>,
    revoked: &'request BTreeSet<String>,
    retirement: Retirement,
}

impl<'request> Tenants<'request> {
    fn new(desired: &'request [DatabaseRequest<'request>], (record, recorded): (&'request Instance, &'request [(String, RoleNames)]), transfers: &Transfers, retirement: Retirement) -> Self {
        let Credentials { logins, overlapping_logins, revoked, .. } = &record.credentials;
        let related = recorded.iter().flat_map(|(_, roles)| roles.iter()).collect::<BTreeSet<_>>();
        let issued = logins.iter().chain(overlapping_logins);
        let clients = record.clients.database_logins(|share| recorded.iter().map(|(_, roles)| roles).find(|roles| roles.writer == share));
        Self {
            databases: desired.iter().map(DatabaseRequest::spec).collect(),
            logins: queues::logins(desired, &BTreeMap::new(), transfers),
            issued: issued.map(|(principal, login)| login.issued(principal)).chain(clients).collect(),
            credentials: passwords(record),
            recorded,
            recorded_logins: recorded_principals(record).filter(|role| !related.contains(role)).collect(),
            revoked,
            retirement,
        }
    }

    fn spec(&self) -> ServerSpec<'_> {
        let Self { databases, logins, issued, credentials, recorded, recorded_logins, revoked, retirement } = self;
        ServerSpec { databases, logins, issued, credentials, recorded, recorded_logins, revoked, retirement: *retirement }
    }

    async fn inspect(self, server: &Server<'_>, (desired, stored): (&'request [DatabaseRequest<'request>], &Instance), transfers: &Transfers) -> Result<Inspection<'request>, DeploymentError> {
        let (observed, unread) = server.observe(&self.spec()).await?;
        let (work, unreviewed) = queues::review(server, (desired, self.recorded), stored, &observed, transfers).await;
        Ok(Inspection { tenants: Self { logins: queues::logins(desired, &work, transfers), ..self }, observed, unread, work, unreviewed })
    }
}

struct Inspection<'request> {
    tenants: Tenants<'request>,
    observed: LiveState,
    unread: BTreeMap<String, PostgresError>,
    work: BTreeMap<&'request str, QueueWork<'request>>,
    unreviewed: BTreeMap<&'request str, DeploymentError>,
}

#[derive(Default)]
pub(crate) struct Review {
    pub(crate) observed: LiveState,
    pub(crate) live: BTreeMap<Address, ResourceObservation>,
    pub(crate) outdated_indexes: BTreeMap<String, OutdatedIndexes>,
    pub(crate) failures: Vec<(Address, DeploymentError)>,
}

impl Review {
    pub(crate) async fn of<'definition, P: 'definition>(
        instance: &'definition services::Instance<P>,
        peers: impl IntoIterator<Item = &'definition services::Instance<P>> + Clone,
        (inputs, state): (&SchemaInputs, &'definition Snapshot),
        is_compatible: bool,
        includes: impl Fn(&Address) -> bool,
        reached: Reached<'_>,
    ) -> Result<Self, DeploymentError> {
        let bindings = Bindings::new(peers.clone());
        let shares =
            instance.shares.iter().map(|share| ShareRequest::new(instance, share, inputs, &bindings, includes(&share.owner) && !inputs.is_unread(&share.owner))).collect::<Result<Vec<_>, _>>()?;
        let requests = shares.iter().filter_map(|share| share.database(state)).collect::<Vec<_>>();
        if !requests.iter().any(|request| request.is_selected) {
            return Ok(Self::default());
        }
        let silent = match reached {
            Reached::Serving(target) => {
                let transfers = transfers((target.docker, target.project), core::iter::once(instance.name()), peers, &state.services, target.bound).await?;
                return Box::pin(review(target, &requests, state, is_compatible, &transfers)).await;
            }
            Reached::Silent(reason) => Some(reason),
            Reached::New => None,
        };
        let live = requests.iter().filter(|request| request.is_selected).map(|request| (request.share.owner.clone(), silent.map_or_else(|| request.absent(), ResourceObservation::unread)));
        Ok(Self { live: live.collect(), ..Self::default() })
    }
}

pub(crate) struct Reconciled {
    pub(crate) leaves_databases: bool = false,
    pub(crate) refused: BTreeSet<Address> = BTreeSet::new(),
    pub(crate) failures: Vec<DeploymentError>,
}

// --- [OPERATIONS] ----------------------------------------------------------------------

// --- [REQUESTS]

pub(crate) fn role_names(database: &str) -> RoleNames { RoleNames { additional: vec![engine_role(database, EngineRole::Mover)], ..RoleNames::derived(database) } }

pub(crate) fn requested_extensions(declared: &BTreeSet<Extension>) -> BTreeMap<String, Option<String>> {
    declared.iter().map(|extension| (extension.name().to_owned(), extension.version().map(str::to_owned))).collect()
}

pub(crate) fn written(settings: &BTreeMap<String, SettingValue>) -> BTreeMap<String, String> { settings.iter().map(|(name, value)| (name.to_ascii_lowercase(), value.to_string())).collect() }

pub(crate) fn configuration(installation: &Installation, settings: &BTreeMap<String, SettingValue>, memory: Option<Size>, storage: Storage) -> Result<Configuration, InvalidSettings> {
    Ok(Configuration { image: pinned(&image(installation)), settings: installation.parameters(settings)?, memory: memory.map(|Size(bytes)| bytes), storage })
}

pub(crate) fn invalid(instance: &Name) -> impl Fn(InvalidSettings) -> DeploymentError { move |source| DeploymentError::Unsupported { target: instance.clone(), reason: source.to_string() } }

// --- [SERVERS]

impl<'target> ServiceTarget<'target> {
    pub(crate) fn postgres(self) -> Result<Server<'target>, RecordError> {
        let Self { docker, project, stored, bound } = self;
        let container = Some(Container { docker, project, name: stored.name.as_ref() });
        let (user, password) = stored.administrator(ADMINISTRATOR)?;
        let former_administrator = stored.instance.credentials.former_administrator.as_ref().and_then(Authority::login);
        let hosting = Hosting::SelfHosted { pooler: stored.instance.ports.get(&POOLER_PORT).copied(), former_administrator, container };
        Ok(Server { system: stored.instance.system_identifier, ..server(Connection { port: stored.port(PORT)?, user, password, .. }, hosting, bound) })
    }
}

pub(crate) const fn server<'server>(administrator: Connection<'server>, hosting: Hosting<'server>, concurrency: NonZero<usize>) -> Server<'server> {
    Server { administrator, hosting, owner: "zirbana", reserved_schemas: RESERVED_SCHEMAS, concurrency, .. }
}

pub(crate) fn recorded_databases(record: &Instance) -> impl Iterator<Item = &str> {
    let owned = record.ownership.iter().flat_map(|owner| owner.shares.keys());
    let issued = record.shares.keys().filter(move |login| record.shares.contains_key(&engine_role(login, EngineRole::Reader)));
    owned.chain(issued).map(String::as_str).unique()
}

pub(crate) fn recorded_principals(record: &Instance) -> impl Iterator<Item = &str> {
    let related = recorded_databases(record).flat_map(|database| role_names(database).iter().map(str::to_owned).collect::<Vec<_>>()).collect::<BTreeSet<_>>();
    let aliases = record.credentials.logins.keys().chain(record.credentials.overlapping_logins.keys());
    record.shares.keys().chain(aliases).filter(move |login| !related.contains(*login)).map(String::as_str).unique()
}

pub(crate) fn recorded_roles(desired: &[DatabaseRequest<'_>], record: &Instance) -> Vec<(String, RoleNames)> {
    let declared = desired.iter().map(|request| {
        let mut roles = request.roles.clone();
        roles.additional.extend(queues::producers(request.share).map(|sender| sender.role.clone()));
        (request.share.object().to_owned(), roles)
    });
    let known = desired.iter().map(|request| request.roles.writer.as_str()).collect::<BTreeSet<_>>();
    let former = recorded_databases(record).filter(|login| !known.contains(login));
    let retained = former.map(|login| (login.to_owned(), role_names(login)));
    declared.chain(retained).collect()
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

// --- [COPIES]

pub(crate) async fn copy(target: ServiceTarget<'_>, desired: &[DatabaseRequest<'_>]) -> Result<(), DeploymentError> {
    let server = target.postgres()?;
    let databases = desired.iter().map(DatabaseRequest::spec).collect::<Vec<_>>();
    let logins = queues::logins(desired, &BTreeMap::new(), &Transfers::default());
    let copied = Box::pin(server.copy(&ServerSpec { databases: &databases, logins: &logins, credentials: &passwords(target.stored.instance), .. })).await;
    copied.map_err(|failure| refused(failure, target.stored.name, desired.iter().exactly_one().ok().map(|request| &request.share.owner)))?;
    let installing = desired.iter().filter_map(|request| Some((request.share.object(), queues::first_work(request)?)));
    let installed = join_all(installing.map(async |(database, work)| queues::apply(&server, database, &work, &|_: &str| true).await)).await;
    DeploymentError::all(installed.into_iter().filter_map(Result::err))
}

pub(crate) async fn discard<'names>(target: ServiceTarget<'_>, names: impl IntoIterator<Item = &'names str>) -> Result<(), DeploymentError> {
    let record = target.stored.instance;
    let databases = names.into_iter().map(|name| (name.to_owned(), record.database_roles(name))).collect::<Vec<_>>();
    let is_last = recorded_databases(record).all(|recorded| databases.iter().any(|(name, _)| name == recorded));
    let senders = recorded_principals(record).filter(|_| is_last).collect::<Vec<_>>();
    Ok(target.postgres()?.drop_databases(&ServerSpec { recorded: &databases, recorded_logins: &senders, .. }).await?)
}

// --- [CLIENTS]

pub(crate) async fn issue_clients<P>(target: ServiceTarget<'_>, shares: &[Share], peers: &[services::Instance<P>], state: &Snapshot) -> Result<(), DeploymentError> {
    let transfers = transfers((target.docker, target.project), core::iter::once(target.stored.name), peers, &state.services, target.bound).await?;
    let requests = shares.iter().filter_map(|share| Some(DatabaseRequest { is_selected: false, ..DatabaseRequest::new(share, state)? })).collect::<Vec<_>>();
    let settled = None::<fn(&Address, Result<(), DeploymentError>)>;
    let reconciled = reconcile(&target.postgres()?, target.stored, &requests, (&transfers, false), async |_, _| Ok(BTreeMap::new()), async |_, _| Ok(()), settled).await?;
    DeploymentError::all(reconciled.failures)
}

pub(crate) async fn end_clients<'user>(target: ServiceTarget<'_>, users: impl IntoIterator<Item = &'user str>) -> Result<(), DeploymentError> {
    let server = target.postgres()?;
    for user in users {
        server.remove_login(user).await?;
    }
    Ok(())
}

// --- [REVIEW]

async fn review(target: ServiceTarget<'_>, requests: &[DatabaseRequest<'_>], state: &Snapshot, is_compatible: bool, transfers: &Transfers) -> Result<Review, DeploymentError> {
    let ServiceTarget { stored, .. } = target;
    let server = target.postgres()?;
    let recorded = recorded_roles(requests, stored.instance);
    let retirement = if requests.iter().all(|request| request.is_selected) { Retirement::Due } else { Retirement::Deferred };
    let mut tenants = Tenants::new(requests, (stored.instance, &recorded), transfers, retirement);
    if !is_compatible {
        tenants.databases.iter_mut().for_each(|database| database.extensions = const { &BTreeMap::new() });
    }
    let Inspection { mut tenants, observed, unread, unreviewed, .. } = tenants.inspect(&server.direct(), (requests, stored.instance), transfers).await?;
    let observed = LiveState { open_files: server.pooler_capacity(), ..observed };
    let deferred = |request: &DatabaseRequest<'_>| !is_compatible && matches!(request.schema, Some(SchemaInput::Captured(_))) && !observed.databases.contains_key(request.share.object());
    tenants.databases.iter_mut().zip(requests).filter(|(_, request)| deferred(request)).for_each(|(database, _)| database.schema = None);
    let spec = tenants.spec();
    let (plan, failed) = server.plan(&spec, &observed, unread).await;
    let selected = requests.iter().filter(|request| request.is_selected);
    let read = selected.clone().filter(|request| !failed.contains_key(request.share.object()) && !unreviewed.contains_key(request.share.object()));
    let ConnectionLimits { unserved, roles, .. } = ConnectionLimits::divide(&spec, &observed, server.concurrency);
    let enough = (!unserved.is_empty()).then(|| spec.connections_for_release(&observed, server.concurrency)).flatten();
    let live = read.map(|request| {
        let live = if deferred(request) {
            ResourceObservation::absent(json!({ "schema": { "first": request.schema.and_then(SchemaInput::files), "unresolved": "the selected PostgreSQL image is not running" } }))
        } else {
            DatabaseReview::new(request, &plan, &observed).observation((&unserved, enough), state)
        };
        let evidence = live.evidence.into_iter().chain(request.logins(&observed, stored.instance, &roles)).collect();
        (request.share.owner.clone(), ResourceObservation { evidence, ..live })
    });
    let live = live.collect();
    let managed_databases = selected.clone().filter(|request| !request.share.is_read()).map(|request| request.share.object()).unique();
    let extended = managed_databases.filter(|database| observed.databases.get(*database).is_some_and(|held| !held.extensions.is_empty()));
    let inspected = stream::iter(extended).map(async |database| {
        let updates = observed.extension_changes.get(database).map_or(&[][..], Vec::as_slice);
        let outdated = OutdatedIndexes::read(&server, database, updates).await;
        outdated.map(|outdated| Some((database.to_owned(), outdated?))).map_err(|failure| (database.to_owned(), failure))
    });
    let (outdated, uninspected): (Vec<_>, Vec<_>) = inspected.buffered(server.concurrency.get()).collect::<Vec<_>>().await.into_iter().partition_result();
    let owner = |database: &str| selected.clone().find(|request| request.share.object() == database).map_or_else(|| stored.instance.address(stored.name), |request| request.share.owner.clone());
    let failures = failed.into_iter().chain(uninspected).map(|(database, failure)| {
        let address = owner(&database);
        let failure = refused(failure, stored.name, Some(&address));
        (address, failure)
    });
    let queues = unreviewed.into_iter().map(|(database, failure)| (owner(database), failure));
    Ok(Review { observed, live, outdated_indexes: outdated.into_iter().flatten().collect(), failures: failures.chain(queues).collect() })
}

// --- [RECONCILIATION]

pub(crate) async fn pool_sizes(server: &Server<'_>, stored: InstanceRecord<'_>, desired: &[DatabaseRequest<'_>]) -> Result<BTreeMap<String, u64>, DeploymentError> {
    let recorded = recorded_roles(desired, stored.instance);
    let tenants = Tenants::new(desired, (stored.instance, &recorded), &Transfers::default(), Retirement::Deferred);
    let spec = tenants.spec();
    let (observed, _) = server.observe(&spec).await?;
    let sizes = ConnectionLimits::divide(&spec, &observed, server.concurrency).pooled;
    Ok(sizes.into_iter().map(|(login, size)| (login.to_owned(), size)).collect())
}

pub(crate) async fn reconcile(
    server: &Server<'_>,
    stored: InstanceRecord<'_>,
    desired: &[DatabaseRequest<'_>],
    (transfers, retires): (&Transfers, bool),
    prepare: impl AsyncFnOnce(&BTreeSet<&Address>, &BTreeMap<&str, u64>) -> Result<BTreeMap<String, u64>, DeploymentError>,
    opened: impl AsyncFn(&DatabaseRequest<'_>, Option<u64>) -> Result<(), DeploymentError>,
    settled: Option<impl Fn(&Address, Result<(), DeploymentError>)>,
) -> Result<Reconciled, DeploymentError> {
    let recorded = recorded_roles(desired, stored.instance);
    let tenants = Tenants::new(desired, (stored.instance, &recorded), transfers, if retires { Retirement::Due } else { Retirement::Deferred });
    let Inspection { tenants, observed, unread, work, unreviewed } = tenants.inspect(server, (desired, stored.instance), transfers).await?;
    let spec = tenants.spec();
    let (plan, unplanned) = server.plan(&spec, &observed, unread).await;
    let sharing = desired.iter().filter(|request| request.is_selected).into_group_map_by(|request| request.share.object());
    let unplanned = unplanned.into_iter().map(|(database, failure)| {
        let owner = sharing.get(database.as_str()).and_then(|requests| requests.first()).map(|request| &request.share.owner);
        let failure = refused(failure, stored.name, owner);
        (database, failure)
    });
    let unreviewed = unreviewed.into_iter().filter(|(database, _)| plan.databases.contains_key(*database)).map(|(database, failure)| (database.to_owned(), failure));
    let failed = unreviewed.chain(unplanned).collect::<BTreeMap<_, _>>();
    let plan = plan.without(&spec, |database| failed.contains_key(database));
    let made = plan.created().filter_map(|database| sharing.get(database)).flatten().map(|request| &request.share.owner).collect::<BTreeSet<_>>();
    let pooled = prepare(&made, &ConnectionLimits::divide(&spec, &observed, server.concurrency).pooled).await?;
    let undeclared = Mutex::new(Vec::new());
    let finish = |database: &str, result: Result<(), DeploymentError>| {
        let mut owners = sharing.get(database).into_iter().flatten().map(|request| &request.share.owner);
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
    let attached = async |database: &str, is_ready: &(dyn Fn(&str) -> bool + Sync)| {
        if let Some(queued) = work.get(database) {
            queues::apply(server, database, queued, is_ready).await?;
        }
        for request in sharing.get(database).into_iter().flatten() {
            opened(request, pooled.get(request.roles.writer.as_str()).copied()).await?;
        }
        Ok(())
    };
    let left = server.apply(&spec, &plan, attached, async |database: &str, result| finish(database, result)).await;
    Ok(Reconciled { leaves_databases: plan.defers, failures: left.into_iter().chain(undeclared.into_inner()).collect(), .. })
}
