use core::{future::ready, iter, mem, num::NonZero};
use std::collections::{BTreeMap, BTreeSet};
use std::path::PathBuf;
use std::sync::{Arc, nonpoison::Mutex};

use futures::future::{OptionFuture, join_all};
use futures::{StreamExt, stream};
use itertools::{Either, Itertools};
use nonempty_collections::{IntoNonEmptyIterator, NEVec, NonEmptyIterator};
use secrecy::SecretString;
use serde_json::{Value, json};
use zirbana::grant::Access;
use zirbana::reference::{Address, Origin};
use zirbana::resource::postgres::{Extension, Limits, Structure};
use zirbana::values::SettingValue;
use zirbana::{errors::Site, names::Name, quantities::Size};
use zirbana_placement::catalog::{Generated, postgres_image};
use zirbana_placement::postgres::{EngineRole, engine_role, role_names};
use zirbana_placement::services::{self, Share, ShareKind};
use zirbana_postgres::databases::{Acquisition, Applied, Database, DatabaseChanges, DatabasePlan, DatabaseRefusal, Effect, LiveState, Refusal, Retirement, SchemaState, Subject};
use zirbana_postgres::docker::{self, Configuration, Container, Storage};
use zirbana_postgres::hazards::HazardKind;
use zirbana_postgres::installation::{ADMINISTRATOR, Installation, InvalidSettings, POOLER_PORT, PORT, RoleNames};
use zirbana_postgres::pgbouncer::PoolerLimits;
use zirbana_postgres::{Connection, DatabaseSpec, Demand, Hosting, PostgresError, Server, ServerPlan, ServerSpec};
use zirbana_postgres::{
    roles::connection_limits::{ConnectionLimits, Shortage},
    roles::{Client, IssuedLogin, LoginSpec, LoginState, PoolerChanges, Role},
    schema::catalog::Compatibility,
    schema::execution::{Approved, Progress, Review as SchemaReview},
};
use zirbana_provisioning::graph::{DataEffect, Interruption};
use zirbana_state::exchange::{self, Stage, Task};

use self::indexes::OutdatedIndexes;
use self::queues::exchange::{MessageExchange, ServerQueues};
use self::queues::{QueueWork, SCHEMA};
use self::schemas::{SchemaInput, SchemaInputs};
use super::{Administration, Place, ServiceTarget, ShareRequest, routers};
use crate::changes::comparison::{Field, Reading};
use crate::changes::observation::{ObservedState, ResourceObservation};
use crate::containers::pinned;
use crate::host::Run;
use crate::operator::Operator;
use crate::state::grants::{Backends, Content, Credential, Login};
use crate::state::record::{Authority, Credentials, Instance, InstanceRecord};
use crate::state::work::observed::{self, Observed};
use crate::state::work::{Resource, databases};
use crate::state::{Claim, Snapshot};
use crate::{DeploymentError, RecordError};

// --- [MODULES] -------------------------------------------------------------------------

pub(crate) mod indexes;
pub(crate) mod maintenance;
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
    pub(crate) needed_versions: BTreeSet<String>,
    pub(crate) former_versions: BTreeSet<String>,
}

impl<'request> DatabaseRequest<'request> {
    pub(crate) fn new(share: &'request Share, state: &Snapshot) -> Option<Self> {
        let ShareKind::Database { extensions, settings, limits, structure, .. } = &share.kind else { return None };
        let former = state.work(&share.owner).and_then(databases::Database::work);
        Some(Self {
            share,
            roles: role_names(&share.native_name),
            extensions: requested_extensions(extensions),
            settings: written(settings),
            limits: *limits,
            surge: former.map_or(share.replicas, |former| former.replicas.max(share.replicas)),
            is_selected: true,
            schema: None,
            needed_versions: structure.as_ref().map_or_default(|_| schemas::needed(state, &share.owner)),
            former_versions: structure.as_ref().map_or_default(|_| schemas::former(state, &share.owner)),
        })
    }

    pub(crate) fn spec<'run>(&'run self, container: Option<Container<'run>>) -> DatabaseSpec<'run> {
        let Limits { reserved_connections, temp_files, .. } = self.limits;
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
            schema: self.schema.and_then(|input| input.desired(container, &self.needed_versions, &self.former_versions)),
            demand: Demand { replicas: self.share.replicas, surge: self.surge, reserved_connections, poolers: 1, direct_readers: true },
            temp_files,
            ..
        }
    }

    fn principals(&self) -> impl Iterator<Item = &str> { self.roles.iter().chain(queues::producers(self.share).map(|sender| sender.role.as_str())) }

    // --- [OBSERVATION]

    const fn structure(&self) -> Option<&'request Structure> { if let ShareKind::Database { structure, .. } = &self.share.kind { structure.as_ref() } else { None } }

    fn absent(&self) -> ResourceObservation { self.schema.map_or_else(|| ObservedState::Absent.into(), SchemaInput::absent) }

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
            let managed = found.and_then(Role::managed);
            let active = found.map(|_| json!(managed.is_some_and(|managed| managed.login == LoginState::Active))).into();
            let compare = |field: &str, expected: Reading, live| {
                let before = if held { expected.clone() } else { Reading::Unknown };
                Field::compared(format!("roles.{role}.{identity}.{field}"), [expected, before, live])
            };
            let enabled = compare("active", json!(true).into(), active);
            let connections = limit.zip(managed).and_then(|(capacity, managed)| compare("connectionLimit", json!(capacity).into(), json!(managed.connection_limit).into()));
            let excess = managed.and_then(|managed| compare("excess", json!([]).into(), json!(managed.excess.iter().map(ToString::to_string).collect::<Vec<_>>()).into()));
            let databases = managed.and_then(|managed| compare("undeclaredDatabases", json!([]).into(), json!(managed.undeclared_databases).into()));
            let settings = managed.and_then(|managed| compare("settingsFollowRole", json!(true).into(), json!(!managed.settings_drifted).into()));
            enabled.into_iter().chain(connections).chain(excess).chain(databases).chain(settings)
        })
    }

    fn drift(&self, found: &Database, state: &Snapshot) -> Vec<Field> {
        let recorded = state.work(&self.share.owner).and_then(databases::Database::work);
        let is_managed = !self.share.is_read();
        let recorded_settings = recorded.map(|recorded| written(&recorded.settings));
        let settings = found.settings.as_ref().filter(|_| is_managed).into_iter().flat_map(|actual| {
            let actual = if found.settings_drifted { actual } else { &self.settings };
            let known = recorded_settings.as_ref();
            let fields = self.settings.keys().chain(actual.keys()).chain(known.into_iter().flat_map(BTreeMap::keys)).unique();
            fields.filter_map(move |name| {
                let reading = |value: Option<&String>| value.map(String::as_str).map(Value::from).into();
                let before = known.map_or(Reading::Unknown, |known| reading(known.get(name)));
                Field::compared(format!("settings.{name}"), [reading(self.settings.get(name)), before, reading(actual.get(name))])
            })
        });
        let recorded_extensions = recorded.map(|recorded| requested_extensions(&recorded.extensions));
        let wanted = self.extensions.iter().filter(|_| is_managed).flat_map(|(extension, version)| {
            let previous = recorded_extensions.as_ref().and_then(|recorded| recorded.get(extension));
            let live = found.extensions.get(extension);
            let presence = Field::compared(format!("extensions.{extension}.installed"), [json!(true).into(), previous.map_or(Reading::Unknown, |_| json!(true).into()), json!(live.is_some()).into()]);
            let reading = |release: Option<&String>| release.map(String::as_str).map_or(Reading::Unknown, |text| Value::from(text).into());
            let version = Field::compared(format!("extensions.{extension}.version"), [reading(version.as_ref()), reading(previous.and_then(Option::as_ref)), reading(live)]);
            presence.into_iter().chain(version)
        });
        let owner = is_managed
            .then(|| {
                let before = recorded.map_or(Reading::Unknown, |recorded| json!(role_names(&recorded.name).database_owner(recorded.structure.is_some())).into());
                Field::compared("owner", [json!(self.roles.database_owner(self.schema.is_some())).into(), before, json!(found.owner).into()])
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
    managed: Option<&'run DatabasePlan<'run>>,
    gains_access: bool,
    is_upgraded: bool,
    compatibility: Option<&'run BTreeMap<String, Compatibility>>,
    logins: BTreeMap<String, Vec<String>>,
}

impl<'run> DatabaseReview<'run> {
    fn new(request: &'run DatabaseRequest<'run>, plan: &'run ServerPlan<'run>, unchanged: &'run BTreeMap<&str, BTreeMap<String, Compatibility>>) -> Self {
        let name = request.share.object();
        let planned = plan.databases.get(name);
        Self {
            request,
            found: plan.observed.databases.get(name),
            managed: planned.filter(|_| !request.share.is_read()),
            gains_access: planned.is_some_and(|planned| planned.readers.contains(&&request.roles)),
            is_upgraded: plan.observed.extension_changes.get(name).into_iter().flatten().any(|change| change.installed.is_some()),
            compatibility: planned.and_then(|planned| planned.schema.as_ref()).map(|proposal| proposal.compatibility()).or_else(|| unchanged.get(name)),
            logins: plan.client_changes(name).map(|(user, changes)| (user.to_owned(), changes.iter().map(ToString::to_string).collect())).collect(),
        }
    }

    fn is_created(&self) -> bool { self.managed.is_some_and(|managed| managed.creation.is_some()) }

    fn proposal(&self) -> Option<&'run Approved> { self.managed?.schema.as_ref().filter(|proposal| proposal.has_changes()) }

    fn differs(&self) -> impl Iterator<Item = &'static str> {
        let managed = self.managed.map(|DatabasePlan { changes: DatabaseChanges { owner, outdated_collation, extensions, privileges, settings, .. }, .. }| {
            [("owner", owner.is_some()), ("settings", settings.is_some()), ("privileges", privileges.is_some()), ("collation", *outdated_collation), ("extensions", extensions.is_some())]
        });
        let others = [("privileges", self.gains_access), ("schema", self.proposal().is_some()), ("logins", !self.logins.is_empty())];
        managed.into_iter().flatten().chain(others).filter_map(|(part, differs)| differs.then_some(part))
    }

    fn completes_review(&self) -> bool {
        let Some(SchemaInput::Captured(input)) = self.request.schema else { return false };
        let is_pending = input.reviewed.as_deref().is_some_and(|reviewed| match reviewed {
            SchemaReview::Files | SchemaReview::Changes { is_new: true, .. } => true,
            SchemaReview::Changes { steps, .. } => !steps.changes.target.is_empty(),
        });
        is_pending && (self.proposal().is_some() || self.found.is_some_and(|found| found.schema.has_version(&input.declared().digest())))
    }

    fn first(&self) -> Option<Vec<PathBuf>> {
        let is_empty = self.found.is_some_and(|found| matches!(found.schema, SchemaState::Empty | SchemaState::Pending));
        let is_reviewed = matches!(self.request.schema, Some(SchemaInput::Captured(input)) if input.reviewed.as_deref() == Some(&SchemaReview::Files));
        let is_first = self.is_created() || self.request.share.origin == Origin::Create && is_empty && is_reviewed;
        self.request.schema.filter(|_| is_first)?.files()
    }

    fn schema(&self) -> Option<observed::Schema> {
        match self.proposal() {
            None => self.completes_review().then_some(observed::Schema::Settled),
            Some(proposal) => {
                let exposes = proposal.hazards().iter().any(|hazard| hazard.kind == HazardKind::ExposeRows);
                let readers = exposes.then(|| Vec::from(self.request.roles.runtime().map(str::to_owned)));
                Some(observed::Schema::Changes { first: self.first(), readers, change: Box::new(observed::SchemaChange::from(proposal)) })
            }
        }
    }

    fn observation(&self, (unserved, enough): (&BTreeMap<&str, Shortage>, Option<u32>), state: &Snapshot) -> ResourceObservation {
        let schema = self.schema();
        let Self { request, found, .. } = *self;
        let crowded = request.roles.runtime().into_iter().filter_map(|login| Some(format!("{} as `{login}`", unserved.get(login)?))).collect::<Vec<_>>();
        let raised = enough.filter(|_| !crowded.is_empty()).map(|enough| format!("`max_connections` of {enough} gives every copy its own"));
        let unserved = crowded.into_iter().chain(raised).collect::<Vec<_>>();
        let stated = |database: observed::Database| (database != observed::Database::default()).then_some(Observed::Database(database));
        if self.is_created() {
            return ResourceObservation { observed: stated(observed::Database { schema, unserved, ..observed::Database::default() }), ..ObservedState::Absent.into() };
        }
        let (interruption, data) = schema.as_ref().map_or((Interruption::None, DataEffect::Retained), |schema| schema.effects(request.structure()));
        let restored = self.managed.filter(|_| matches!(request.schema, Some(SchemaInput::Applied { .. }))).map(|managed| &managed.changes);
        let database = observed::Database {
            schema,
            compatibility: self.compatibility.cloned().unwrap_or_default(),
            unserved,
            settings: restored.and_then(|changes| changes.settings).map(|settings| settings.declared.clone()),
            extensions: restored.and_then(|changes| changes.extensions.as_ref()).map(|update| update.extensions.clone()),
            former_owners: self.managed.and_then(|managed| managed.changes.privileges.as_ref()?.former_owners.clone()).unwrap_or_default(),
            logins: self.logins.clone(),
        };
        let catalog = self.proposal().and_then(|proposal| {
            let declared = json!(proposal.steps.changes.target);
            let recorded = if found.is_some_and(|found| found.schema.has_version(&proposal.version)) { declared.clone().into() } else { Reading::Unknown };
            Field::compared("schema.catalog", [declared.into(), recorded, json!(proposal.live).into()])
        });
        ResourceObservation {
            state: self.differs().map(str::to_owned).collect::<BTreeSet<_>>().into(),
            effects: Some((if self.is_upgraded { Interruption::Unknown } else { interruption }, data)),
            fields: BTreeMap::from([(None, found.map_or_default(|found| request.drift(found, state)).into_iter().chain(catalog).collect())]),
            observed: stated(database),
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
    clients: Vec<Client<'request>>,
    credentials: BTreeMap<String, &'request SecretString>,
    recorded: &'request [(String, RoleNames)],
    recorded_logins: Vec<&'request str>,
    revoked: &'request BTreeSet<String>,
    retirement: Retirement,
}

impl<'request> Tenants<'request> {
    fn new(
        desired: &'request [DatabaseRequest<'request>],
        (InstanceRecord { name, instance: record }, recorded): (InstanceRecord<'request>, &'request [(String, RoleNames)]),
        container: Option<Container<'request>>,
        state: &'request Snapshot,
        queues: ServerQueues<'_>,
        retirement: Retirement,
    ) -> Self {
        let Credentials { logins, overlapping_logins, revoked, .. } = &record.credentials;
        let related = recorded.iter().flat_map(|(_, roles)| roles.iter()).collect::<BTreeSet<_>>();
        let issued = logins.iter().chain(overlapping_logins);
        Self {
            databases: desired.iter().map(|request| routed(request.spec(container), record)).collect(),
            logins: queues::logins(desired, &BTreeMap::new(), queues).into_iter().map(|login| LoginSpec { poolers: poolers(record), ..login }).collect(),
            issued: issued.map(|(principal, login)| login.issued(principal)).collect(),
            clients: state.clients(name, recorded),
            credentials: passwords(record),
            recorded,
            recorded_logins: recorded_principals(record).filter(|role| !related.contains(role)).collect(),
            revoked,
            retirement,
        }
    }

    fn spec(&self) -> ServerSpec<'_> {
        let Self { databases, logins, issued, clients, credentials, recorded, recorded_logins, revoked, retirement } = self;
        ServerSpec { databases, logins, issued, clients, credentials, recorded, recorded_logins, revoked, retirement: *retirement, .. }
    }

    async fn inspect(self, server: &Server<'_>, (desired, stored): (&'request [DatabaseRequest<'request>], &Instance), queues: ServerQueues<'_>) -> Result<Inspection<'request>, DeploymentError> {
        let observed = server.observe(&self.spec()).await?;
        let (work, unreviewed) = queues::review((desired, self.recorded), stored, &observed, queues);
        let returning = desired.iter().filter(|request| request.is_selected && observed.databases.contains_key(request.share.object()));
        let returning = returning.filter_map(|request| Some((request.share, request.schema?.returning()?)));
        let unfit = stream::iter(returning)
            .then(async |(share, version)| Some((share.object(), unfit_version(server, (&share.owner, share.object()), version).await?)))
            .filter_map(ready)
            .collect::<Vec<_>>()
            .await;
        let unreviewed = unreviewed.into_iter().chain(unfit).collect();
        let logins = queues::logins(desired, &work, queues).into_iter().map(|login| LoginSpec { poolers: poolers(stored), ..login });
        Ok(Inspection { tenants: Self { logins: logins.collect(), ..self }, observed, work, unreviewed })
    }
}

struct Inspection<'request> {
    tenants: Tenants<'request>,
    observed: LiveState,
    work: BTreeMap<&'request str, QueueWork<'request>>,
    unreviewed: BTreeMap<&'request str, DeploymentError>,
}

#[derive(Default)]
pub(crate) struct Review {
    pub(crate) observed: LiveState,
    pub(crate) observations: BTreeMap<Address, ResourceObservation>,
    pub(crate) outdated_indexes: BTreeMap<String, OutdatedIndexes>,
    pub(crate) failures: Vec<(Address, DeploymentError)>,
}

impl Review {
    pub(crate) async fn of<'definition, P: 'definition>(
        instance: &'definition services::Instance<P>,
        queues: ServerQueues<'_>,
        (inputs, state): (&SchemaInputs, &'definition Snapshot),
        is_compatible: bool,
        includes: impl Fn(&Address) -> bool,
        reached: Reached<'_>,
    ) -> Result<Self, DeploymentError> {
        let shares = instance.shares.iter().map(|share| ShareRequest::new(instance.name(), share, inputs, includes(&share.owner) && !inputs.is_unread(&share.owner)));
        let shares = shares.collect::<Result<Vec<_>, _>>()?;
        let requests = shares.iter().filter_map(|share| share.database(state)).collect::<Vec<_>>();
        if !requests.iter().any(|request| request.is_selected) {
            return Ok(Self::default());
        }
        let silent = match reached {
            Reached::Serving(target) => return Box::pin(review(target, &requests, state, is_compatible, queues)).await,
            Reached::Silent(reason) => Some(reason),
            Reached::New => None,
        };
        let observe = |request: &DatabaseRequest<'_>| silent.map_or_else(|| request.absent(), |reason| ResourceObservation::unread(reason.to_owned()));
        let observations = requests.iter().filter(|request| request.is_selected).map(|request| (request.share.owner.clone(), observe(request)));
        Ok(Self { observations: observations.collect(), ..Self::default() })
    }
}

pub(crate) struct Reconciled {
    pub(crate) leaves_databases: bool = false,
    pub(crate) refused: BTreeSet<Address> = BTreeSet::new(),
    pub(crate) locked: BTreeSet<String> = BTreeSet::new(),
    pub(crate) changes: PoolerChanges = PoolerChanges { databases: BTreeSet::new(), logins: BTreeMap::new() },
    pub(crate) copies: BTreeMap<Address, usize> = BTreeMap::new(),
    pub(crate) failures: Vec<DeploymentError>,
}

// --- [OPERATIONS] ----------------------------------------------------------------------

// --- [REQUESTS]

pub(crate) fn requested_extensions(declared: &BTreeSet<Extension>) -> BTreeMap<String, Option<String>> {
    declared.iter().map(|extension| (extension.name().to_owned(), extension.version().map(str::to_owned))).collect()
}

pub(crate) fn written(settings: &BTreeMap<String, SettingValue>) -> BTreeMap<String, String> { settings.iter().map(|(name, value)| (name.to_ascii_lowercase(), value.to_string())).collect() }

pub(crate) fn former_administrator(record: &Instance) -> Option<(String, SecretString)> {
    record.credentials.former_administrator.as_ref().and_then(Authority::login).map(|(user, password)| (user.to_owned(), password.clone()))
}

pub(crate) fn configuration(installation: &Installation, settings: &BTreeMap<String, SettingValue>, memory: Option<Size>, storage: Storage) -> Result<Configuration, InvalidSettings> {
    Ok(Configuration { image: pinned(postgres_image(installation)), settings: installation.parameters(settings)?, memory: memory.map(|Size(bytes)| bytes), storage, .. })
}

pub(crate) fn invalid(instance: &Name) -> impl Fn(InvalidSettings) -> DeploymentError { move |source| DeploymentError::Unsupported { target: instance.clone(), reason: source.to_string() } }

// --- [SERVERS]

impl<'target> ServiceTarget<'target> {
    pub(crate) fn postgres(self) -> Result<docker::Instance<'target>, RecordError> {
        let Self { docker, project, stored, bound } = self;
        let (user, password) = stored.administrator(ADMINISTRATOR)?;
        let hosting = Hosting::SelfHosted { pooler: stored.member.ports.get(&POOLER_PORT).copied() };
        let server = Server { system: stored.instance.cluster().and_then(|cluster| cluster.system), ..server(Connection { port: stored.port(PORT)?, user, password, .. }, hosting, bound) };
        let container = Container { docker, project, name: stored.name.as_ref(), .. };
        Ok(stored.member.directory.as_deref().map_or(container, |data_directory| Container { data_directory, ..container }).server(server))
    }
}

pub(crate) const fn server(administrator: Connection<'_>, hosting: Hosting, concurrency: NonZero<usize>) -> Server<'_> {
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

pub(super) fn attributed(failure: PostgresError, owner: &Address) -> DeploymentError {
    let at = |field: &str| Site::from(owner.clone()).keys(&["postgres", field]);
    match failure {
        PostgresError::Independent(failures) => failures.into_nonempty_iter().map(|cause| attributed(cause, owner)).collect::<NEVec<_>>().into(),
        PostgresError::Database(DatabaseRefusal { reason: Refusal::Connections { available }, .. }) =>
            at("limits").refuse(format!("asks for more connections than its server has left, which gives {available} to every replica of it")).into(),
        PostgresError::Database(refusal @ DatabaseRefusal { reason: Refusal::SchemaManagement, .. }) => at("structure").refuse(refusal.to_string()).into(),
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

pub(super) async fn unfit_version(server: &Server<'_>, (owner, database): (&Address, &str), version: &str) -> Option<DeploymentError> {
    let refuse = |reason: String| Site::from(owner.clone()).keys(&["postgres", "structure"]).refuse(reason).into();
    match server.schema_compatibility(database, &BTreeSet::from([version.to_owned()])).await {
        Err(failure) => Some(failure.into()),
        Ok(answers) => answers.into_values().find_map(|answer| match answer {
            Compatibility::Compatible { .. } => None,
            Compatibility::Unrecorded => Some(refuse(format!("the database has no record of the schema {version} that this release declared"))),
            Compatibility::Incompatible(obstacles) => Some(refuse(format!("this release no longer works with the database: {}", obstacles.iter().format(", ")))),
        }),
    }
}

// --- [COPIES]

pub(crate) async fn copy(target: ServiceTarget<'_>, desired: &[DatabaseRequest<'_>], queues: ServerQueues<'_>) -> Result<(), DeploymentError> {
    let server = target.postgres()?;
    let databases = desired.iter().map(|request| request.spec(server.container)).collect::<Vec<_>>();
    let logins = queues::logins(desired, &BTreeMap::new(), queues);
    let copied = Box::pin(server.copy(&ServerSpec { databases: &databases, logins: &logins, credentials: &passwords(target.stored.instance), .. })).await;
    copied.map_err(|failure| attributed(failure, &desired.iter().exactly_one().map_or_else(|_| target.stored.instance.address(target.stored.name), |request| request.share.owner.clone())))?;
    let installing = desired.iter().map(async |request| match queues.work(&request.roles)? {
        Some(work) => queues::apply(&server, request.share.object(), &work, None).await,
        None => Ok(()),
    });
    let installed = join_all(installing).await;
    DeploymentError::all(installed.into_iter().filter_map(Result::err))
}

pub(crate) fn departing<'record>(record: &'record Instance, names: &BTreeSet<&str>) -> (Vec<(String, RoleNames)>, Vec<&'record str>) {
    let is_last = recorded_databases(record).all(|recorded| names.contains(recorded));
    (names.iter().map(|&name| (name.to_owned(), record.database_roles(name))).collect(), recorded_principals(record).filter(|_| is_last).collect())
}

pub(crate) async fn discard(target: ServiceTarget<'_>, names: &BTreeSet<&str>) -> Result<(), DeploymentError> {
    let (databases, senders) = departing(target.stored.instance, names);
    Ok(target.postgres()?.drop_databases(&ServerSpec { recorded: &databases, recorded_logins: &senders, .. }).await?)
}

// --- [CLIENTS]

impl Snapshot {
    fn clients<'request>(&'request self, instance: &Name, recorded: &'request [(String, RoleNames)]) -> Vec<Client<'request>> {
        let clients = self.lent_logins(instance).filter(|(.., lent)| lent.stage != Stage::Ending).filter_map(|(object, lease, lent)| {
            let (Content::Database(database), Some(Credential::Database { login, reader, .. })) = (&object.content, &lent.credential) else { return None };
            let (_, roles) = recorded.iter().find(|(_, roles)| roles.writer == object.share)?;
            let issued = |login: &'request Login, principal: &'request str| IssuedLogin { user: &login.user, principal, password: &login.password, database };
            let principal = match lease.terms.access {
                Access::Read => &roles.viewer,
                Access::Write => &roles.editor,
            };
            Some(Client { login: issued(login, principal), reader: reader.as_ref().map(|reader| issued(reader, &roles.viewer)), demand: lease.demand().into() })
        });
        clients.collect()
    }
}

pub(crate) async fn lend(
    operator: &Operator<'_>,
    server: &Administration<'_>,
    (state, claim): (&Snapshot, &Claim),
    (instance, shares): (&Name, &[Share]),
    tasks: Vec<Task<Backends>>,
    queues: ServerQueues<'_>,
) -> Result<Vec<Result<Task<Backends>, (Address, DeploymentError)>>, DeploymentError> {
    let stored = state.services.stored(instance)?;
    let (ending, issuing): (Vec<_>, Vec<_>) = tasks.into_iter().partition(|task| matches!(task.effect, exchange::Effect::End));
    let ended = stream::iter(ending).then(async |task| {
        let ended = end_client(server, claim, &task).await;
        (task, ended)
    });
    let ended = ended.collect::<Vec<_>>().await;

    let requests = shares.iter().filter_map(|share| Some(DatabaseRequest { is_selected: false, ..DatabaseRequest::new(share, state)? })).collect::<Vec<_>>();
    let recorded = recorded_roles(&requests, stored.instance);
    let tenants = Tenants::new(&requests, (stored, &recorded), server.container, state, queues, Retirement::Deferred);
    let spec = tenants.spec();
    let mut plan = server.plan(&spec, server.observe(&spec).await?).await;
    let unserved = mem::take(&mut plan.refused);
    claim.admit().await?;
    let unsettled = Mutex::new(Vec::new());
    let settled = async |database: &str, applied: Result<(), PostgresError>| unsettled.lock().extend(applied.err().map(|failure| (Subject::Database(database.to_owned()), failure)));
    let changing = async {
        let narrowed = server.narrow(&plan).await;
        let Applied { poolers, failures } = server.apply(&plan, async |_: &str| Ok(()), |_, _| (), settled).await;
        Ok::<_, DeploymentError>((follow(server, &plan, poolers).await.and(narrowed).map_err(DeploymentError::from), failures))
    };
    let (followed, failures) = Box::pin(routers::divide(operator, (state, stored), &own_limits(&plan.limits, &requests), changing)).await?;
    let connections = plan.limits.pooled.values().sum::<u64>() + shares.iter().flat_map(queues::producers).count() as u64;
    let divided = match server.place {
        Place::Supplier(opened) if !issuing.is_empty() => opened.divide_pools(stored, &plan.limits.pooled, connections).await,
        Place::Supplier(_) | Place::Machine => Ok(BTreeMap::new()),
    };
    let (sizes, undivided) = divided.map_or_else(|failure| (BTreeMap::new(), Some(failure)), |sizes| (sizes, None));
    let unapplied = failures.into_iter().chain(unsettled.into_inner()).map(|failed| (true, failed));
    let failed = unserved.into_iter().map(|refused| (false, refused)).chain(unapplied);
    let failed = failed.map(|(is_planned, (subject, failure))| (subject, is_planned, Arc::new(attributed(failure, &state.services.address(stored.name))))).collect::<Vec<_>>();

    let client = |task: &Task<Backends>| spec.clients.iter().find(|client| task.credential.as_ref().is_some_and(|credential| credential.user() == client.login.user));
    let concerns = |subject: &Subject, client: &Client<'_>| match subject {
        Subject::Role(role) => client.logins().any(|login| [login.user, login.principal].contains(&role.as_str())),
        Subject::Database(name) => client.logins().any(|login| login.database == name),
    };
    let is_answered = |subject: &Subject| issuing.iter().filter_map(client).any(|client| concerns(subject, client));
    let (unlimited, others): (Vec<_>, Vec<_>) = failed.iter().filter(|(subject, ..)| !is_answered(subject)).partition_map(|(subject, is_planned, failure)| match subject {
        Subject::Role(_) if *is_planned => Either::Left(Arc::clone(failure)),
        Subject::Role(_) | Subject::Database(_) => Either::Right((state.services.address(stored.name), DeploymentError::from(Arc::clone(failure)))),
    });
    let unfollowed = followed.err().into_iter().chain(undivided).map(Arc::new).chain(unlimited).collect::<Vec<_>>();
    let entering = stream::iter(issuing).map(async |mut task| {
        let entered = async {
            let client = client(&task).ok_or_else(|| stored.missing(format!("login of `{}` to `{}`", task.consumer, task.object)))?;
            let hindered = failed.iter().filter(|(subject, ..)| concerns(subject, client)).map(|(.., failure)| failure).chain(&unfollowed);
            DeploymentError::all(hindered.map(|failure| Arc::clone(failure).into()))?;
            for login in client.logins() {
                server.verify_login(login.user, login.password, login.database).await?;
            }
            let IssuedLogin { user, password, database, .. } = client.login;
            match (server.place, sizes.get(user)) {
                (Place::Supplier(opened), Some(&size)) => opened.pool(server, (database, None), ((user, password), user), size).await,
                (Place::Supplier(_), None) | (Place::Machine, _) => Ok(None),
            }
        };
        match entered.await {
            Ok(pool) => {
                task.credential = task.credential.map(|credential| credential.pooled(pool));
                Ok(task)
            }
            Err(failure) => Err((task.object, failure)),
        }
    });
    let issued = entering.buffer_unordered(server.concurrency.get()).collect::<Vec<_>>().await;
    let widened = match server.place {
        Place::Supplier(opened) if unfollowed.is_empty() => opened.settle_pools(stored, plan.limits.pooled.iter().map(|(login, size)| (*login, *size)), connections).await,
        Place::Supplier(_) | Place::Machine => Ok(()),
    };
    let unfollowed = unfollowed.into_iter().chain(widened.err().map(Arc::new)).collect::<Vec<_>>();
    let concluded = |task: Task<Backends>, own: Option<DeploymentError>| match DeploymentError::all(own.into_iter().chain(unfollowed.iter().map(|failure| Arc::clone(failure).into()))) {
        Ok(()) => Ok(task),
        Err(failure) => Err((task.object, failure)),
    };
    let ended = ended.into_iter().map(|(task, ended)| concluded(task, ended.err()));
    let issued = issued.into_iter().map(|issued| issued.and_then(|task| concluded(task, None)));
    Ok(ended.chain(issued).chain(others.into_iter().map(Err)).collect())
}

pub(super) async fn end_client(server: &Administration<'_>, claim: &Claim, task: &Task<Backends>) -> Result<(), DeploymentError> {
    match server.place {
        Place::Supplier(opened) => opened.close_pools(task.credential.iter().flat_map(Credential::users)).await?,
        Place::Machine => (),
    }
    for user in task.credential.iter().flat_map(Credential::users) {
        claim.admit().await?;
        server.follow(server.end_client(user).await?).await?;
    }
    Ok(())
}

// --- [REVIEW]

async fn review(target: ServiceTarget<'_>, requests: &[DatabaseRequest<'_>], state: &Snapshot, is_compatible: bool, queues: ServerQueues<'_>) -> Result<Review, DeploymentError> {
    let ServiceTarget { stored, .. } = target;
    let server = target.postgres()?;
    let recorded = recorded_roles(requests, stored.instance);
    let retirement = if requests.iter().all(|request| request.is_selected) { Retirement::Due } else { Retirement::Deferred };
    let undrawn = SecretString::default();
    let mut tenants = Tenants::new(requests, (*stored, &recorded), server.container, state, queues, retirement);
    if !is_compatible {
        tenants.databases.iter_mut().for_each(|database| database.extensions = const { &BTreeMap::new() });
    }
    let Inspection { mut tenants, observed, unreviewed, .. } = tenants.inspect(&server, (requests, stored.instance), queues).await?;
    requests.iter().flat_map(DatabaseRequest::principals).for_each(|role| _ = tenants.credentials.entry(role.to_owned()).or_insert(&undrawn));
    let unevaluated = |request: &DatabaseRequest<'_>| request.schema.filter(|_| !is_compatible && !observed.databases.contains_key(request.share.object()))?.files();
    let unevaluated = requests.iter().filter_map(|request| Some((&request.share.owner, unevaluated(request)?))).collect::<BTreeMap<_, _>>();
    tenants.databases.iter_mut().zip(requests).filter(|(_, request)| unevaluated.contains_key(&request.share.owner)).for_each(|(database, _)| database.schema = None);
    let spec = tenants.spec();
    let mut plan = server.plan(&spec, observed).await;
    let refusals = mem::take(&mut plan.refused);
    let selected = requests.iter().filter(|request| request.is_selected);
    let is_planned = |database: &str| !refusals.contains_key(&Subject::Database(database.to_owned())) && !unreviewed.contains_key(database);
    let read = selected.clone().filter(|request| is_planned(request.share.object()));
    let is_unchanged = |database: &str| plan.observed.databases.contains_key(database) && plan.databases.get(database).is_none_or(|planned| planned.schema.is_none());
    let versions = |request: &DatabaseRequest<'_>| request.needed_versions.iter().chain(request.schema.and_then(SchemaInput::returning)).cloned().collect::<BTreeSet<_>>();
    let judged = read.clone().filter(|request| is_unchanged(request.share.object())).map(|request| (request.share.object(), versions(request))).filter(|(_, versions)| !versions.is_empty());
    let judging = stream::iter(judged).map(async |(database, versions)| {
        let answers = server.schema_compatibility(database, &versions).await;
        answers.map(|answers| (database, answers)).map_err(|failure| (Subject::Database(database.to_owned()), failure))
    });
    let (judged, unjudged): (BTreeMap<_, _>, Vec<_>) = judging.buffered(server.concurrency.get()).collect::<Vec<_>>().await.into_iter().partition_result();
    let ConnectionLimits { unserved, roles, required, .. } = &plan.limits;
    let enough = (!unserved.is_empty()).then_some(*required);
    let observations = read.map(|request| {
        let observation = match unevaluated.get(&request.share.owner) {
            Some(files) => {
                let schema = observed::Schema::Unresolved { reason: "the selected PostgreSQL image is not running".to_owned(), first: Some(files.clone()) };
                ResourceObservation { observed: Some(schema.into()), ..ObservedState::Absent.into() }
            }
            None => DatabaseReview::new(request, &plan, &judged).observation((unserved, enough), state),
        };
        let fields = observation.fields.into_values().flatten().chain(request.logins(&plan.observed, stored.instance, roles)).collect();
        (request.share.owner.clone(), ResourceObservation { fields: BTreeMap::from([(None, fields)]), ..observation })
    });
    let observations = observations.collect();
    let managed_databases = selected.clone().filter(|request| !request.share.is_read()).map(|request| request.share.object()).unique();
    let extended = managed_databases.filter(|database| plan.observed.databases.get(*database).is_some_and(|held| !held.extensions.is_empty()));
    let inspected = stream::iter(extended).map(async |database| {
        let updates = plan.observed.extension_changes.get(database).map_or(&[][..], Vec::as_slice);
        let outdated = OutdatedIndexes::read(&server, database, updates).await;
        outdated.map(|outdated| Some((database.to_owned(), outdated?))).map_err(|failure| (Subject::Database(database.to_owned()), failure))
    });
    let (outdated, uninspected): (Vec<_>, Vec<_>) = inspected.buffered(server.concurrency.get()).collect::<Vec<_>>().await.into_iter().partition_result();
    let owner = |database: &str| selected.clone().find(|request| request.share.object() == database).map_or_else(|| stored.instance.address(stored.name), |request| request.share.owner.clone());
    let failures = refusals.into_iter().chain(uninspected).chain(unjudged).map(|(subject, failure)| {
        let address = match &subject {
            Subject::Database(database) => owner(database),
            Subject::Role(_) => stored.instance.address(stored.name),
        };
        let failure = attributed(failure, &address);
        (address, failure)
    });
    let queues = unreviewed.into_iter().map(|(database, failure)| (owner(database), failure));
    Ok(Review { observed: plan.observed, observations, outdated_indexes: outdated.into_iter().flatten().collect(), failures: failures.chain(queues).collect() })
}

// --- [RECONCILIATION]

fn poolers(record: &Instance) -> u32 { u32::try_from(record.poolers.len()).unwrap_or(u32::MAX).max(1) }

fn routed<'request>(database: DatabaseSpec<'request>, record: &Instance) -> DatabaseSpec<'request> {
    DatabaseSpec { demand: Demand { poolers: poolers(record), direct_readers: record.poolers.is_empty(), ..database.demand }, ..database }
}

fn own_limits(limits: &ConnectionLimits<'_>, requests: &[DatabaseRequest<'_>]) -> PoolerLimits {
    let consumers = requests.iter().flat_map(|request| iter::once(request.roles.writer.as_str()).chain(queues::producers(request.share).map(|sender| sender.role.as_str())));
    limits.poolers(&BTreeMap::from([((), consumers.collect())])).into_values().next().unwrap_or_default()
}

pub(crate) async fn pooled(target: ServiceTarget<'_>, shares: &[Share], (state, queues): (&Snapshot, ServerQueues<'_>)) -> Result<(PoolerLimits, BTreeMap<String, SecretString>), DeploymentError> {
    let (server, stored) = (target.postgres()?, *target.stored);
    let requests = shares.iter().filter_map(|share| Some(DatabaseRequest { is_selected: false, ..DatabaseRequest::new(share, state)? })).collect::<Vec<_>>();
    let recorded = recorded_roles(&requests, stored.instance);
    let tenants = Tenants::new(&requests, (stored, &recorded), server.container, state, queues, Retirement::Deferred);
    let spec = tenants.spec();
    let limits = ConnectionLimits::divide(&spec, server.observe(&spec).await?.capacity, server.concurrency);
    let limits = own_limits(&limits, &requests);
    let logins = server.login_secrets(&limits.users.keys().map(String::as_str).collect::<Vec<_>>()).await?;
    Ok((limits, logins))
}

pub(crate) async fn divide(
    operator: &Operator<'_>,
    server: &Server<'_>,
    (state, stored): (&Snapshot, InstanceRecord<'_>),
    shares: &[Share],
    queues: ServerQueues<'_>,
) -> Result<(PoolerLimits, BTreeMap<String, SecretString>), DeploymentError> {
    let requests = shares.iter().filter_map(|share| Some(DatabaseRequest { is_selected: false, ..DatabaseRequest::new(share, state)? })).collect::<Vec<_>>();
    let recorded = recorded_roles(&requests, stored.instance);
    let tenants = Tenants::new(&requests, (stored, &recorded), server.container, state, queues, Retirement::Deferred);
    let spec = tenants.spec();
    let mut plan = server.plan(&spec, server.observe(&spec).await?).await;
    plan.refused.clear();
    let limits = own_limits(&plan.limits, &requests);
    let changing = async {
        server.narrow(&plan).await?;
        let Applied { failures, .. } = server.apply(&plan, async |_: &str| Ok(()), |_, _| (), async |_: &str, _: Result<(), PostgresError>| ()).await;
        DeploymentError::all(failures.into_values().map(DeploymentError::from))?;
        Ok::<_, DeploymentError>(server.limit(&plan).await?)
    };
    Box::pin(routers::divide(operator, (state, stored), &limits, changing)).await?;
    let logins = server.login_secrets(&limits.users.keys().map(String::as_str).collect::<Vec<_>>()).await?;
    Ok((limits, logins))
}

async fn follow(server: &Server<'_>, plan: &ServerPlan<'_>, poolers: PoolerChanges) -> Result<(), PostgresError> {
    server.limit(plan).await?;
    server.follow(poolers).await
}

pub(crate) async fn pool_sizes(
    server: &Server<'_>,
    stored: InstanceRecord<'_>,
    desired: &[DatabaseRequest<'_>],
    (state, exchange): (&Snapshot, &MessageExchange),
) -> Result<BTreeMap<String, u64>, DeploymentError> {
    let recorded = recorded_roles(desired, stored.instance);
    let tenants = Tenants::new(desired, (stored, &recorded), server.container, state, exchange.server(stored.name), Retirement::Deferred);
    let spec = tenants.spec();
    let sizes = ConnectionLimits::divide(&spec, server.observe(&spec).await?.capacity, server.concurrency).pooled;
    Ok(sizes.into_iter().map(|(login, size)| (login.to_owned(), size)).collect())
}

pub(crate) async fn reconcile(
    (run, operator, server): (Option<&Run>, &Operator<'_>, &Server<'_>),
    (stored, state): (InstanceRecord<'_>, &Snapshot),
    desired: &[DatabaseRequest<'_>],
    (queues, retires): (ServerQueues<'_>, bool),
    prepare: impl AsyncFnOnce(&BTreeSet<&Address>, &BTreeMap<&str, u64>) -> Result<BTreeMap<String, u64>, DeploymentError>,
    opened: impl AsyncFn(&DatabaseRequest<'_>, Option<u64>) -> Result<(), DeploymentError>,
    settled: Option<impl Fn(&Address, Result<(), DeploymentError>)>,
) -> Result<Reconciled, DeploymentError> {
    let recorded = recorded_roles(desired, stored.instance);
    let tenants = Tenants::new(desired, (stored, &recorded), server.container, state, queues, if retires { Retirement::Due } else { Retirement::Deferred });
    let Inspection { tenants, observed, work, unreviewed } = tenants.inspect(server, (desired, stored.instance), queues).await?;
    let spec = tenants.spec();
    let mut plan = server.plan(&spec, observed).await;
    let sharing = desired.iter().filter(|request| request.is_selected).into_group_map_by(|request| request.share.object());
    let lent = spec.clients.iter().flat_map(Client::logins).map(|login| login.user).collect::<BTreeSet<_>>();
    let own = stored.instance.address(stored.name);
    let is_own = |subject: &Subject| !matches!(subject, Subject::Role(role) if lent.contains(role.as_str()));
    let (unplanned, unusable): (Vec<_>, Vec<_>) = mem::take(&mut plan.refused).into_iter().filter(|(subject, _)| is_own(subject)).partition_map(|(subject, failure)| match subject {
        Subject::Database(database) => {
            let owner = sharing.get(database.as_str()).and_then(|requests| requests.first()).map(|request| &request.share.owner);
            let failure = attributed(failure, owner.unwrap_or(&own));
            Either::Left((database, failure))
        }
        Subject::Role(_) => Either::Right(attributed(failure, &own)),
    });
    let unreviewed = unreviewed.into_iter().filter(|(database, _)| plan.databases.contains_key(*database)).map(|(database, failure)| (database.to_owned(), failure));
    let failed = unreviewed.chain(unplanned).collect::<BTreeMap<_, _>>();
    let plan = plan.without(|database| failed.contains_key(database));
    let made = plan.created().filter_map(|database| sharing.get(database)).flatten().map(|request| &request.share.owner).collect::<BTreeSet<_>>();
    let pooled = prepare(&made, &plan.limits.pooled).await?;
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
    let attached = async |database: &str| match work.get(database) {
        Some(queued) => queues::apply(server, database, queued, state.runs_queue_schedules()).await,
        None => Ok(()),
    };
    let completed = async |database: &str, applied: Result<(), DeploymentError>| {
        let requests = sharing.get(database).into_iter().flatten();
        let is_settled = plan.databases.get(database).is_some_and(|planned| planned.schema.is_some());
        let owned = requests.clone().filter(|request| !request.share.is_read() && !is_settled);
        let structure = owned.filter_map(|request| request.structure()).find(|structure| !structure.partitions.is_empty());
        let completing = async {
            applied?;
            OptionFuture::from(structure.map(async |structure| maintenance::create(server, database, structure).await)).await.transpose()?;
            for request in requests {
                opened(request, pooled.get(request.roles.writer.as_str()).copied()).await?;
            }
            Ok::<_, DeploymentError>(())
        };
        finish(database, Box::pin(completing).await);
    };
    let observers = sharing.iter().filter_map(|(&database, requests)| Some((database, run?.schema_observer(&requests.first()?.share.owner)))).collect::<BTreeMap<_, _>>();
    let report = |database: &str, progress: Progress<'_>| observers.get(database).into_iter().for_each(|observe| observe(progress));
    let changing = async {
        let narrowed = server.narrow(&plan).await;
        let Applied { poolers, failures } = server.apply(&plan, attached, report, completed).await;
        let has_routers = stored.instance.poolers.values().any(|pooler| pooler.is_ready);
        let (kept, changes) = if has_routers { (PoolerChanges::default(), poolers) } else { (poolers, PoolerChanges::default()) };
        Ok::<_, DeploymentError>((changes, failures, follow(server, &plan, kept).await.and(narrowed).err().map(DeploymentError::from)))
    };
    let (changes, failures, unfollowed) = Box::pin(routers::divide(operator, (state, stored), &own_limits(&plan.limits, desired), changing)).await?;
    let copies = desired.iter().filter_map(|request| Some((request.share.owner.clone(), usize::try_from(*plan.limits.copies.get(request.roles.writer.as_str())?).unwrap_or(usize::MAX))));
    Ok(Reconciled {
        leaves_databases: plan.defers,
        changes,
        copies: copies.collect(),
        failures: failures.into_iter().filter(|(subject, _)| is_own(subject)).map(|(_, failure)| failure).chain(unusable).chain(undeclared.into_inner()).chain(unfollowed).collect(),
        ..
    })
}
