use core::num::NonZero;
use std::collections::{BTreeMap, BTreeSet};
use std::sync::nonpoison::Mutex;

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
use zirbana_postgres::databases::{Acquisition, DatabaseRefusal, Effect, LiveState, Refusal, SchemaState, ServerPlan, ServerSpec};
use zirbana_postgres::docker::{Configuration, Container};
use zirbana_postgres::hazards::HazardKind;
use zirbana_postgres::installation::{ADMINISTRATOR, Installation, InvalidSettings, POOLER_PORT, PORT, RoleNames};
use zirbana_postgres::schema::changes::{Lock, Work};
use zirbana_postgres::{DatabaseChange, DatabaseSpec, Endpoints, PostgresError, Server};
use zirbana_postgres::{
    roles::{LoginSpec, Role, RoleChange, RoleState, connection_limits::ConnectionLimits},
    schema::Comparison,
    schema::Reviewed,
};
use zirbana_provisioning::graph::{DataEffect, Interruption};

use self::indexes::OutdatedIndexes;
use self::queues::{QueueWork, SCHEMA};
use self::schemas::{SchemaInput, SchemaInputs};
use super::{ServiceTarget, ShareRequest};
use crate::changes::{ObservedState, ResourceObservation};
use crate::containers::pinned;
use crate::drift::{Field, Reading};
use crate::record::{Authority, Instance, InstanceRecord};
use crate::worker::{Transfers, transfers};
use crate::{DeploymentError, RecordError, state::Snapshot};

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
            replicas: self.share.replicas,
            surge: self.surge,
            reserved_connections,
            temp_file_percent: temp_file_percent.map(Percent::get),
        }
    }

    fn principals(&self) -> impl Iterator<Item = &str> { self.roles.iter().chain(queues::producers(self.share).map(|sender| sender.role.as_str())) }

    // --- [OBSERVATION]

    fn absent(&self) -> ResourceObservation { ResourceObservation::absent(self.schema.map_or(Value::Null, SchemaInput::first)) }

    fn live(&self, plan: &ServerPlan, observed: &LiveState, (unserved, enough): (&BTreeMap<&str, u64>, Option<u32>), state: &Snapshot) -> ResourceObservation {
        let name = self.share.object();
        let concerns = |change: &DatabaseChange| match change {
            DatabaseChange::GrantAccess { roles } => *roles == self.roles,
            _ => !self.share.is_read(),
        };
        let changes = plan.databases.get(name).into_iter().flatten().filter(|change| concerns(change));
        let creating = changes.clone().any(|change| matches!(change, DatabaseChange::Create { .. }));
        let compared = changes.clone().find_map(|change| match change {
            DatabaseChange::ApplySchema(schema) => schema.compared.as_ref().map(Result::as_deref),
            _ => None,
        });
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
                let effects = planned.hazards.iter().filter_map(|hazard| match hazard.kind {
                    HazardKind::ExposeRows => None,
                    HazardKind::AlterColumnType | HazardKind::RestartSequence => Some(DataEffect::Rewritten),
                    HazardKind::DropSchema | HazardKind::DropTable | HazardKind::DropColumn | HazardKind::DropSequence | HazardKind::DropType => Some(DataEffect::Deleted),
                });
                let data = effects.chain(is_rewritten.then_some(DataEffect::Rewritten)).max_by_key(|effect| *effect == DataEffect::Deleted).unwrap_or(DataEffect::Retained);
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

    // --- [DRIFT]

    fn logins<'held>(
        &'held self,
        observed: &'held LiveState,
        issued: &'held BTreeMap<String, Role>,
        stored: &'held Instance,
        allocations: &'held BTreeMap<&'held str, i32>,
    ) -> impl Iterator<Item = Field> + 'held {
        let principals = self.principals().filter_map(move |role| Some((role, *allocations.get(role)?)));
        let identities = principals.flat_map(move |(role, limit)| {
            let current = stored.credentials.logins.get(role);
            let primary = current.map(|login| (role, "issued", true, issued.get(&login.user), Some(limit)));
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

pub(crate) enum Reached<'target> {
    New,
    Serving(ServiceTarget<'target>),
    Silent(&'static str),
}

struct Inspection<'request> {
    observed: LiveState,
    unread: BTreeMap<String, PostgresError>,
    work: BTreeMap<&'request str, QueueWork<'request>>,
    unreviewed: BTreeMap<&'request str, DeploymentError>,
    logins: Vec<LoginSpec<'request>>,
    recorded_logins: Vec<&'request str>,
}

impl<'request> Inspection<'request> {
    async fn read(
        server: &Server<'_>,
        stored: &'request Instance,
        requests: &'request [DatabaseRequest<'request>],
        recorded: &'request [(String, RoleNames)],
        databases: &[DatabaseSpec<'_>],
        transfers: &Transfers,
        retires: bool,
    ) -> Result<Self, DeploymentError> {
        let declared = queues::logins(requests, &BTreeMap::new(), transfers);
        let recorded_logins = if retires {
            let expected = recorded.iter().flat_map(|(_, roles)| roles.iter()).collect::<BTreeSet<_>>();
            recorded_principals(stored).filter(|role| !expected.contains(role) && !stored.credentials.revoked.contains(*role)).collect::<Vec<_>>()
        } else {
            Vec::new()
        };
        let spec = ServerSpec { databases, logins: &declared, recorded, recorded_logins: &recorded_logins };
        let (observed, unread) = server.observe(&spec, &passwords(stored)).await?;
        let (work, unreviewed) = queues::review(server, (requests, recorded), stored, &observed, transfers).await;
        let logins = queues::logins(requests, &work, transfers);
        Ok(Self { observed, unread, work, unreviewed, logins, recorded_logins })
    }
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
        let shares = instance.shares.iter().map(|share| ShareRequest::new(instance, share, inputs, &bindings, includes(&share.owner))).collect::<Result<Vec<_>, _>>()?;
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
    pub(crate) failures: Vec<DeploymentError>,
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

pub(crate) const fn server(endpoints: Endpoints<'_>, concurrency: NonZero<usize>) -> Server<'_> { Server { endpoints, owner: "zirbana", reserved_schemas: RESERVED_SCHEMAS, concurrency, .. } }

pub(crate) fn recorded_databases(record: &Instance) -> impl Iterator<Item = &str> {
    let owned = record.ownership.iter().flat_map(|owner| owner.shares.keys());
    let issued = record.shares.keys().filter(move |login| record.shares.contains_key(&engine_role(login, EngineRole::Reader)));
    owned.chain(issued).map(String::as_str).unique()
}

pub(crate) fn recorded_principals(record: &Instance) -> impl Iterator<Item = &str> {
    let databases = recorded_databases(record).flat_map(|database| {
        let RoleNames { writer, reader, owner, additional } = role_names(database);
        [writer, reader, owner].into_iter().chain(additional)
    });
    let related = databases.collect::<BTreeSet<_>>();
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

// --- [REVIEW]

async fn review(target: ServiceTarget<'_>, requests: &[DatabaseRequest<'_>], state: &Snapshot, is_compatible: bool, transfers: &Transfers) -> Result<Review, DeploymentError> {
    let ServiceTarget { stored, .. } = target;
    let server = target.postgres()?;
    let direct = Server { endpoints: Endpoints { pooler: None, ..server.endpoints }, ..server };
    let mut databases = requests.iter().map(DatabaseRequest::spec).collect::<Vec<_>>();
    if !is_compatible {
        databases.iter_mut().for_each(|database| database.extensions = const { &BTreeMap::new() });
    }
    let recorded = recorded_roles(requests, stored.instance);
    let complete = requests.iter().all(|request| request.is_selected);
    let Inspection { observed, unread, unreviewed, logins, recorded_logins, .. } = Inspection::read(&direct, stored.instance, requests, &recorded, &databases, transfers, complete).await?;
    let observed = LiveState { open_files: server.pooler_capacity(), ..observed };
    let deferred = |request: &DatabaseRequest<'_>| !is_compatible && matches!(request.schema, Some(SchemaInput::Captured(_))) && !observed.databases.contains_key(request.share.object());
    databases.iter_mut().zip(requests).filter(|(_, request)| deferred(request)).for_each(|(database, _)| database.schema = None);
    let spec = ServerSpec { databases: &databases, logins: &logins, recorded: &recorded, recorded_logins: &recorded_logins };
    let (plan, failed) = server.plan(&spec, &observed, unread).await;
    let selected = requests.iter().filter(|request| request.is_selected);
    let read = selected.clone().filter(|request| !failed.contains_key(request.share.object()) && !unreviewed.contains_key(request.share.object()));
    let ConnectionLimits { unserved, roles, .. } = ConnectionLimits::divide(&spec, &observed, server.concurrency);
    let enough = (!unserved.is_empty()).then(|| spec.connections_for_release(&observed, server.concurrency)).flatten();
    let selected_roles = selected.clone().flat_map(DatabaseRequest::principals).filter(|role| roles.contains_key(role));
    let aliases = selected_roles.filter_map(|principal| {
        let login = stored.instance.credentials.logins.get(principal)?;
        Some((principal, login.user.as_str(), &login.password))
    });
    let issued = server.issued_logins(aliases).await?;
    let live = read
        .map(|request| {
            let mut live = if deferred(request) {
                ResourceObservation::absent(json!({ "schema": { "first": request.schema.and_then(SchemaInput::files), "unresolved": "the selected PostgreSQL image is not running" } }))
            } else {
                request.live(&plan, &observed, (&unserved, enough), state)
            };
            live.evidence.extend(request.logins(&observed, &issued, stored.instance, &roles));
            (request.share.owner.clone(), live)
        })
        .collect();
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
    let Inspection { observed, unread, work, unreviewed, logins, recorded_logins } = Inspection::read(server, stored.instance, desired, &recorded, &databases, transfers, retires).await?;
    let spec = ServerSpec { databases: &databases, logins: &logins, recorded: &recorded, recorded_logins: &recorded_logins };
    let (plan, unplanned) = server.plan(&spec, &observed, unread).await;
    let credentials = &stored.instance.credentials;
    let aliases = || credentials.logins.iter().chain(&credentials.overlapping_logins);
    let active = spec.databases.iter().flat_map(|database| database.roles.runtime()).chain(spec.logins.iter().map(|login| login.role)).collect::<BTreeSet<_>>();
    let released = recorded.iter().filter(|(_, roles)| credentials.revoked.contains(&roles.writer));
    let movers = released.clone().filter_map(|(_, roles)| roles.additional.first()).map(String::as_str).filter(|role| !active.contains(role)).collect::<BTreeSet<_>>();
    let replacements = aliases().filter(|(role, _)| movers.contains(role.as_str()));
    let rotated = server.issued_logins(replacements.clone().map(|(role, login)| (role.as_str(), login.user.as_str(), &login.password))).await?;
    let remaining = replacements.filter_map(|(role, login)| {
        let enabled = rotated.get(&login.user).is_some_and(|user| !matches!(user.state, RoleState::Disabled | RoleState::Unmanaged));
        let pooled = observed.pooler.as_ref().is_some_and(|pooler| pooler.users.contains_key(&login.user));
        (enabled || pooled).then_some(role.as_str())
    });
    let disabling = movers.iter().copied().filter(|role| plan.roles.get(*role).is_some_and(|steps| steps.contains(&RoleChange::Disable)));
    let closing = disabling.chain(remaining).collect::<BTreeSet<_>>();
    let sharing = desired.iter().into_group_map_by(|request| request.share.object());
    let is_selected = |database: &str| sharing.get(database).map_or(retires, |requests| requests.iter().any(|request| request.is_selected));
    let unplanned = unplanned.into_iter().map(|(database, failure)| {
        let first = sharing.get(database.as_str()).and_then(|requests| requests.iter().find(|request| request.is_selected));
        let failure = refused(failure, stored.name, first.map(|request| &request.share.owner));
        (database, failure)
    });
    let failed = unreviewed.into_iter().map(|(database, failure)| (database.to_owned(), failure)).chain(unplanned);
    let failed = failed.filter(|(database, _)| is_selected(database)).collect::<BTreeMap<_, _>>();
    let mut plan = plan.without(&spec, |database| failed.contains_key(database)).of(&spec, is_selected);
    let selected = desired.iter().filter(|request| request.is_selected);
    let current = selected.clone().flat_map(DatabaseRequest::principals).collect::<BTreeSet<_>>();
    plan.pooler_limits.iter_mut().for_each(|limits| {
        let issued = aliases().filter_map(|(principal, login)| Some((login.user.clone(), *limits.users.get(principal)?))).collect::<Vec<_>>();
        limits.users.extend(issued);
        if !retires && let Some(pooler) = &observed.pooler {
            let preserved = pooler.users.iter().filter(|(role, _)| !current.contains(role.as_str()));
            limits.users.extend(preserved.map(|(role, &capacity)| (role.clone(), capacity)));
        }
    });
    let revoked = released.flat_map(|(_, roles)| roles.iter()).collect::<BTreeSet<_>>();
    let withdrawn = |role: &str| credentials.revoked.contains(role) || revoked.contains(role) && !active.contains(role) && !closing.contains(role);
    plan.roles.retain(|role, _| !withdrawn(role));
    let leaves_databases = !retires && (!closing.is_empty() || plan.roles.values().flatten().any(|change| matches!(change, RoleChange::LeaveDatabases(_) | RoleChange::Disable)));
    if leaves_databases {
        plan.roles.retain(|_, changes| {
            changes.retain(|change| !matches!(change, RoleChange::LeaveDatabases(_)));
            !changes.is_empty() && !changes.contains(&RoleChange::Disable)
        });
    }
    let making = plan.created().collect::<BTreeSet<_>>();
    created(&selected.filter(|request| making.contains(request.share.object())).map(|request| &request.share.owner).collect()).await?;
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
        for (principal, login) in
            aliases().filter(|(principal, login)| login.object == database && (retires || current.contains(principal.as_str())) && active.contains(principal.as_str()) && is_ready(principal))
        {
            let _changing = modifying_logins.lock().await;
            server.configure_login(principal, &login.user, &login.password).await?;
        }
        for request in sharing.get(database).into_iter().flatten().filter(|request| request.is_selected) {
            opened(request, pooled.get(request.roles.writer.as_str()).copied()).await?;
        }
        Ok(())
    };
    let left = server.apply(&plan, &ready, &|role| stored.instance.share_secret(role, Generated::Password), attached, async |database: &str, result| finish(database, result)).await;
    let stale = aliases().filter(|(principal, login)| retires && is_selected(&login.object) && !withdrawn(principal) && !active.contains(principal.as_str()));
    let stale = stream::iter(stale).filter_map(async |(_, login)| server.remove_login(&login.user).await.err().map(DeploymentError::from)).collect::<Vec<_>>().await;
    Ok(Reconciled { leaves_databases, failures: left.into_iter().chain(undeclared.into_inner()).chain(stale).collect() })
}
