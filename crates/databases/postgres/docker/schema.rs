use core::{fmt::Display, iter};
use std::collections::{BTreeMap, BTreeSet};
use std::{borrow::Cow, error::Report, path::PathBuf};

use futures::future::OptionFuture;
use futures::stream::{self, StreamExt};
use itertools::{Either, Itertools, chain};
use secrecy::ExposeSecret;
use serde::Deserialize;
use sqlx::{FromRow, PgConnection, types::Json};
use zirbana_docker::{Docker, Namespace};
use zirbana_registry::PinnedImage;

use super::manifest::{self, Replica};
use super::programs::{Session, TemporaryServer, WORKING_DIRECTORY, limits};
use super::{containers::Storage, containers::upload};
use crate::configuration;
use crate::databases::{DatabaseRefusal, Effect as DeclarationEffect, Refusal, Settings, UndeclaredSettings, settings};
use crate::errors::PostgresError;
use crate::extensions::ExtensionChange;
use crate::installation::QualifiedName;
use crate::partitions::{self, Partitioning, Table};
use crate::roles::random_password;
use crate::schema::catalog::{Catalog, Compatibility, Detail, Id, Interface, Kind, Origin, Scope, View, Work};
use crate::schema::changes::{Changes, Conflict, Disposition, Effect, Extent, Retention, Step};
use crate::schema::execution::{Approved, Environment, Proposal, RUN_SETTINGS, RehearsedStep, Review, Run, State, Steps};
use crate::schema::installation::{self, Installation};
use crate::schema::renames::{Judgement, Limitation, Transition};
use crate::schema::versions::{Records, SCHEMA, Version};
use crate::schema::{Declaration, digest};
use crate::server::{Hosting, MAINTENANCE_SETTINGS, Server, literal};

// --- [VALUES] --------------------------------------------------------------------------

const DECLARATION_EFFECTS: &str = include_str!("schema/declaration_effects.sql");

const REHEARSAL: &str = include_str!("schema/rehearsal.sql");

const REHEARSAL_SCHEMA: &str = "schema rehearsal";

const CLUSTER: &[u8] = b"SELECT jsonb_build_object('major', current_setting('server_version_num')::int / 10000, 'roles', (SELECT jsonb_agg(rolname) FROM pg_catalog.pg_roles),
    'extensions', (SELECT jsonb_agg(name) FROM pg_catalog.pg_available_extensions))";

// --- [TYPES] ---------------------------------------------------------------------------

// --- [REQUESTS]

#[derive(Debug, Clone, Copy)]
pub struct Evaluation<'run> {
    pub docker: &'run Docker,
    pub namespace: &'run Namespace,
    pub image: &'run PinnedImage,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum Existence {
    New,
    Adopted,
    Managed,
}

pub(crate) struct SchemaRequest<'plan> {
    pub(crate) database: &'plan str,
    pub(crate) existence: Existence,
    pub(crate) evaluation: Evaluation<'plan>,
    pub(crate) owner: &'plan str,
    pub(crate) roles: Vec<&'plan str>,
    pub(crate) declaration: Declaration<'plan>,
    pub(crate) extensions: &'plan [ExtensionChange],
    pub(crate) settings: Option<Settings<'plan>>,
}

// --- [OBSERVATIONS]

#[derive(Deserialize)]
struct Relation {
    table: QualifiedName,
    rows: u64,
    total: u64,
    hides_rows: bool,
    fired_triggers: Vec<FiredTrigger>,
    bounds: Vec<String>,
}

impl Relation {
    const fn bytes(&self, work: Work) -> Option<u64> {
        match work {
            Work::Definition => None,
            Work::Scan | Work::Build | Work::Backfill => Some(self.rows),
            Work::Rewrite => Some(self.total),
        }
    }
}

#[derive(Deserialize)]
struct FiredTrigger {
    name: String,
    columns: BTreeSet<String>,
}

#[derive(Deserialize)]
struct Holder {
    owner: String,
    admits: bool,
}

struct Observation {
    state: State,
    replica: Replica,
    installation: Vec<String>,
    partitions: Partitions,
    major: i32,
    foreign_objects: BTreeMap<Id, Holder>,
    relations: BTreeMap<String, Relation>,
}

#[derive(Deserialize)]
struct Cluster {
    major: i32,
    roles: BTreeSet<String>,
    extensions: BTreeSet<String>,
}

#[derive(Deserialize)]
struct ForbiddenStatement {
    path: PathBuf,
    statement: String,
    effect: DeclarationEffect,
}

#[derive(Deserialize)]
struct RehearsedEffect {
    #[serde(flatten)]
    effect: Effect,
    origin: Option<String>,
}

// --- [PARTITIONS]

type Partitions = BTreeMap<QualifiedName, PlannedPartitions>;

struct PlannedPartitions {
    missing: BTreeMap<QualifiedName, String>,
    excess: Option<Limitation>,
}

impl PlannedPartitions {
    fn new(name: &QualifiedName, table: &Table<'_>) -> Self {
        let excess = table.excess().and_then(|refusal| match refusal {
            partitions::Refusal::Locks { needed, available } => Some(Limitation::Locks { table: name.clone(), needed, available }),
            partitions::Refusal::Absent | partitions::Refusal::Unpartitioned | partitions::Refusal::Key { .. } | partitions::Refusal::DefaultPartition => None,
        });
        Self { missing: table.missing().into_iter().map(|partition| (partition.name.clone(), partition.to_string())).collect(), excess }
    }
}

// --- [ENVIRONMENTS]

impl Environment {
    fn names(&self) -> [Vec<Cow<'_, str>>; 2] {
        let reserved = self.reserved.iter().map(|schema| Cow::Borrowed(schema.as_str())).chain([Cow::Borrowed(REHEARSAL_SCHEMA)]);
        [reserved.collect(), self.partitions.keys().map(|table| Cow::Owned(table.sql())).collect()]
    }

    pub(crate) async fn observe(&self, connection: &mut PgConnection) -> Result<(State, String), PostgresError> { self.read(connection, false).await.map(|(state, _, basis)| (state, basis)) }

    async fn read(&self, connection: &mut PgConnection, is_template: bool) -> Result<(State, Replica, String), PostgresError> {
        let names = self.names();
        let [reserved, partitioned] = names.each_ref().map(|names| names.iter().map(Cow::as_ref).collect_vec());
        let state = State::read(&mut *connection, &Scope { reserved: &reserved, partitioned: &partitioned, .. }).await?;
        let replica = Replica::read(connection, manifest::Scope { is_template, .. }).await?;
        let extensions = replica.extensions.iter().map(|extension| &extension.create).collect_vec();
        let basis = digest([serde_json::json!([self.inputs, replica.create, replica.prepare, extensions]).to_string(), state.catalog.digest()]);
        Ok((state, replica, basis))
    }

    fn query(&self) -> String {
        let names = self.names();
        let [reserved, partitioned] = names.each_ref().map(|names| names.iter().map(Cow::as_ref).collect_vec());
        format!("BEGIN;\n{};\n{};\nCOMMIT;\n", Scope { reserved: &reserved, partitioned: &partitioned, .. }.settings(), Catalog::QUERY)
    }
}

struct Comparison<'run> {
    request: SchemaRequest<'run>,
    environment: Environment,
}

impl<'run> Comparison<'run> {
    fn new(request: SchemaRequest<'run>, reserved_schemas: &[&str], settings: &BTreeMap<String, String>) -> Self {
        let Declaration { renames, partitions, .. } = request.declaration;
        let image = &request.evaluation.image.digest;
        let inputs = serde_json::json!([Catalog::QUERY, DECLARATION_EFFECTS, SCHEMA.declaration, image, settings, reserved_schemas, renames, partitions.iter().collect_vec()]);
        let inputs = digest([inputs.to_string()]);
        let environment = Environment { reserved: reserved_schemas.iter().map(|&schema| schema.to_owned()).collect(), partitions: partitions.clone(), inputs };
        Self { request, environment }
    }

    fn is_new(&self) -> bool { self.request.existence == Existence::New }

    const fn is_pending(&self) -> bool { !self.request.extensions.is_empty() || self.request.settings.is_some() }

    fn refused(&self, reason: impl Display) -> PostgresError { PostgresError::refused(format_args!("database `{}`", self.request.database), reason) }

    fn conflicting(&self, conflict: Conflict) -> PostgresError { PostgresError::Conflict { subject: format!("database `{}`", self.request.database), conflict: Box::new(conflict) } }

    // --- [OBSERVATION]

    async fn observe(&self, connection: &mut PgConnection) -> Result<Either<Option<Approved>, Observation>, PostgresError> {
        #[derive(FromRow)]
        struct Row {
            major: i32,
            is_standby: bool,
            foreign_objects: Json<BTreeMap<Id, Holder>>,
            relations: Json<BTreeMap<String, Relation>>,
        }
        let row = sqlx::query_as::<_, Row>(include_str!("schema/observation.sql")).bind(SCHEMA.name).fetch_one(&mut *connection).await?;
        let Row { major, is_standby, foreign_objects: Json(foreign_objects), relations: Json(relations) } = row;
        (!is_standby).ok_or_else(|| self.refused("stands on a standby, which takes no change of a schema. Use the address of its primary"))?;
        let records = Id { kind: Kind::Schema, path: SCHEMA.name.to_owned() };
        self.permitted(foreign_objects.get_key_value(&records).filter(|(_, holder)| !holder.admits))?;
        let (state, replica, basis) = self.environment.read(&mut *connection, self.is_new()).await?;
        let mut partitions = Partitions::new();
        for (name, partitioning) in &self.environment.partitions {
            let table = Table::read(&mut *connection, name, partitioning).await?.ok();
            partitions.extend(table.map(|table| (name.clone(), PlannedPartitions::new(name, &table))));
        }
        let Declaration { needed_versions, .. } = self.request.declaration;
        match state.settled(&self.request.declaration.digest(), &basis, needed_versions).filter(|_| !self.is_pending()).cloned() {
            Some(version) => {
                let is_missing = partitions.values().any(|planned| !planned.missing.is_empty());
                let evaluated = is_missing.then(|| Evaluated::settled(&state, version, partitions, needed_versions));
                Ok(Either::Left(evaluated.map(|evaluated| self.approve(evaluated, state, Vec::new(), BTreeSet::new(), None)).transpose()?))
            }
            None => {
                let Installation { statements: installation, .. } = installation::plan(&mut *connection, &SCHEMA).await?;
                Ok(Either::Right(Observation { state, replica, installation, partitions, major, foreign_objects, relations }))
            }
        }
    }

    // --- [PROPOSAL]

    async fn propose(&self, administrator: Session<'_>, observation: Observation, free_bytes: Option<u64>) -> Result<Approved, PostgresError> {
        let cluster = administrator.read::<Cluster>(CLUSTER).await?;
        let unlike = || self.refused(format_args!("runs on PostgreSQL {}, where the image that evaluates its schema has {}", observation.major, cluster.major));
        (observation.major == cluster.major).ok_or_else(unlike)?;
        let evaluating = Box::pin(self.evaluate(administrator, &cluster, &observation)).await;
        let evaluated = evaluating.map_err(|failure| self.unevaluated(failure, &observation.replica, &cluster.extensions))?;
        let Observation { state, installation, partitions, foreign_objects, relations, .. } = observation;
        self.permitted(self.foreign_objects(&foreign_objects, &evaluated.declared, &evaluated.steps.changes))?;
        let filled = evaluated.steps.iter().filter_map(|step| if let Step::Backfill { relation, columns } = step { Some((relation, columns)) } else { None });
        let filled = filled.filter_map(|(relation, columns)| Some((relation, columns, self.observed(&relations, &state.catalog, relation)?))).collect_vec();
        let counts = |relation: &Relation| matches!(self.environment.partitions.get(&relation.table), Some(Partitioning::Count { .. }));
        let is_read = |relation: &Relation| counts(relation) || filled.iter().any(|(.., filled)| filled.table == relation.table);
        PostgresError::unless(
            format_args!("database `{}`", self.request.database),
            relations.iter().filter(|(_, relation)| relation.hides_rows && is_read(relation)).map(|(table, _)| {
                format!("hides rows of {table} from the login that has to read all of them. Take `FORCE ROW LEVEL SECURITY` off in a change before this one, or use a login with `BYPASSRLS`")
            }),
        )?;
        let fired_triggers = filled.iter().flat_map(|(table, columns, relation)| {
            let is_fired = move |trigger: &&FiredTrigger| trigger.columns.is_empty() || columns.iter().any(|fill| trigger.columns.contains(&fill.column));
            relation.fired_triggers.iter().filter(is_fired).map(move |trigger| Id { kind: Kind::Trigger, path: format!("{table}.{}", trigger.name) })
        });
        let fired_triggers = fired_triggers.collect();
        let evaluated = Evaluated { partitions: evaluated.partitions.into_iter().chain(partitions).collect(), ..evaluated };
        self.approve(evaluated, state, installation, fired_triggers, free_bytes)
    }

    fn unevaluated(&self, failure: PostgresError, replica: &Replica, available: &BTreeSet<String>) -> PostgresError {
        let (excluded, needed) = replica.excluded(available).map_or_else(|needed| (BTreeSet::new(), Some(needed)), |excluded| (excluded, None));
        let requested = self.request.extensions.iter().map(|extension| extension.name.clone()).filter(|name| !available.contains(name));
        let absent = excluded.into_iter().map(|extension| extension.name).chain(requested).unique().map(|name| format!("extension {name} is missing on the server"));
        match needed.map(|needed| needed.to_string()).into_iter().chain(absent).join("\n").as_str() {
            "" => failure,
            missing => self.refused(format_args!("cannot be compared with its schema on the temporary server: {}\n{missing}", Report::new(failure))),
        }
    }

    fn approve(&self, evaluated: Evaluated, state: State, installation: Vec<String>, fired_triggers: BTreeSet<Id>, free_bytes: Option<u64>) -> Result<Approved, PostgresError> {
        let SchemaRequest { database, owner, declaration, .. } = &self.request;
        let Evaluated { start, outcome, steps, rehearsal, partitions, limitations, version, declared, adopted } = evaluated;
        let (observed, State { catalog, records }) = (state.stage(), state);
        let (partitions, excesses): (Vec<_>, Vec<_>) = partitions.into_values().map(|PlannedPartitions { missing, excess }| (missing, excess)).unzip();
        let proposal = Proposal {
            database: (*database).to_owned(),
            version: declaration.digest(),
            is_new: self.is_new(),
            live: catalog.digest(),
            installation,
            steps,
            rehearsal,
            partitions: partitions.into_iter().flatten().collect(),
            limitations: limitations.into_iter().chain(excesses.into_iter().flatten()).collect(),
            fired_triggers,
        };
        let run = Run {
            owner: (*owner).to_owned(),
            limits: declaration.limits,
            environment: self.environment.clone(),
            observed,
            start: State { catalog: start, records },
            outcome,
            version,
            declared,
            adopted,
            needed_versions: declaration.needed_versions.clone(),
            former_versions: declaration.former_versions.clone(),
        };
        proposal.approve(run, declaration.reviewed, declaration.allowed_hazards, free_bytes)
    }

    async fn evaluate(&self, administrator: Session<'_>, cluster: &Cluster, Observation { state, replica, relations, .. }: &Observation) -> Result<Evaluated, PostgresError> {
        let Declaration { renames, needed_versions, reviewed, .. } = self.request.declaration;
        let copy = self.copy(administrator, replica, cluster, &cluster.roles).await?;
        copy.extend(cluster).await?;
        let pristine = OptionFuture::from(matches!(reviewed, Some(Review::Files)).then(|| copy.catalog())).await.transpose()?;
        let (declared, partitions) = (copy.declare().await?, copy.partitions().await?);
        administrator.psql(b"DROP DATABASE :\"target\" WITH (FORCE)", &["-v", &format!("target={}", self.request.database)]).await?;

        let copy = self.copy(administrator, replica, cluster, &replica.roles.keys().chain(&cluster.roles).cloned().collect()).await?;
        copy.restore(state, relations).await?;
        copy.extend(cluster).await?;
        let start = if self.is_pending() { copy.catalog().await?.with_external(&state.catalog) } else { state.catalog.clone() };
        let due = Transition { live: &start, declared: &declared, renames, records: &state.records, needed: needed_versions }.due()?;
        let before = copy.run(&due.before, relations).await?;
        copy.judge(&due.judgements).await?;
        let prepared = if due.before.is_empty() { start.clone() } else { copy.catalog().await?.with_external(&start) };

        let is_adopted = |id: &Id| declared.get(id).is_none() && prepared.get(id).is_some_and(|object| object.origin != Origin::Managed);
        let adopts = self.request.existence == Existence::Adopted && state.records.versions.is_empty();
        let adopted = prepared.ids().filter(|id| adopts && is_adopted(id)).cloned().collect::<BTreeSet<_>>();
        let excluded = &state.records.excluded | &adopted;
        let needed = needed_versions.iter().map(|version| (version, state.records.interface(version)));
        let (interfaces, unrecorded): (BTreeMap<String, Interface>, Vec<_>) = needed.partition_map(|(version, recorded)| match recorded {
            Some(interface) => Either::Left((version.clone(), interface.clone())),
            None => Either::Right((version.clone(), Compatibility::Unrecorded)),
        });
        let retention = Retention { versions: &interfaces, excluded: &excluded, renamed: &due.renamed, .. };
        let changes = self.difference(&prepared, &declared, &retention, pristine.as_ref())?;
        let changes = Changes { compatibility: changes.compatibility.into_iter().chain(unrecorded).collect(), ..changes };

        let steps = Steps { before: due.before, changes, after: due.after };
        let following = copy.run(steps.changes.steps.iter().chain(&steps.after), relations).await?;
        let outcome = copy.catalog().await?.comparable();
        let is_kept = |(id, disposition): (&Id, &Disposition)| matches!(disposition, Disposition::Compatibility | Disposition::Deferred { .. }) && outcome.get(id).is_some();
        let kept_for = if steps.changes.dispositions.iter().any(is_kept) { needed_versions.clone() } else { BTreeSet::new() };
        let deferred = steps.changes.dispositions.values().filter_map(|disposition| if let Disposition::Deferred { hazard, .. } = disposition { hazard.clone() } else { None });
        let version = Version { interface: declared.interface(), basis: String::new(), approved: deferred.collect(), kept_for };
        Ok(Evaluated {
            start,
            outcome,
            steps,
            rehearsal: before.into_iter().chain(following).collect(),
            partitions,
            limitations: due.limitations,
            version,
            declared: declared.ids().cloned().collect(),
            adopted,
        })
    }

    fn difference(&self, live: &Catalog, declared: &Catalog, retention: &Retention<'_>, pristine: Option<&Catalog>) -> Result<Changes, PostgresError> {
        let reviewed = match self.request.declaration.reviewed {
            Some(Review::Changes { steps, .. }) => Some(Cow::Borrowed(&steps.changes)),
            Some(Review::Files) => pristine.map(|pristine| pristine.changes(declared, &Retention { .. })).transpose().map_err(|conflict| self.conflicting(conflict))?.map(Cow::Owned),
            None => None,
        };
        let changes = match &reviewed {
            Some(reviewed) => live.remaining_changes(declared, retention, reviewed),
            None => live.changes(declared, retention).map(Some),
        };
        changes.map_err(|conflict| self.conflicting(conflict))?.ok_or_else(|| self.refused("has schema changes that differ from the review"))
    }

    fn foreign_objects<'schema>(
        &'schema self,
        foreign: &'schema BTreeMap<Id, Holder>,
        declared: &'schema BTreeSet<Id>,
        changes: &'schema Changes,
    ) -> impl Iterator<Item = (&'schema Id, &'schema Holder)> {
        let renames = self.request.declaration.renames;
        let holds_declared = |schema: &Id| declared.iter().any(|id| id.path.strip_prefix(schema.path.as_str()).is_some_and(|rest| rest.starts_with('.')));
        let is_changed = move |id: &Id| match changes.dispositions.get(id) {
            Some(disposition) => *disposition != Disposition::Excluded,
            None => declared.contains(id) || renames.target(&id.path).is_some() || id.kind == Kind::Schema && holds_declared(id),
        };
        foreign.iter().filter(move |(id, holder)| is_changed(id) && (!holder.admits || changes.dispositions.get(*id) == Some(&Disposition::Dropped)))
    }

    fn permitted<'schema>(&self, foreign: impl IntoIterator<Item = (&'schema Id, &'schema Holder)>) -> Result<(), PostgresError> {
        let SchemaRequest { database, owner, .. } = &self.request;
        PostgresError::unless(format_args!("login `{owner}`"), foreign.into_iter().map(|(id, holder)| format!("cannot change {id} of database `{database}`, which belongs to `{}`", holder.owner)))
    }

    fn observed<'relations>(&self, relations: &'relations BTreeMap<String, Relation>, live: &Catalog, table: &str) -> Option<&'relations Relation> {
        let renames = self.request.declaration.renames;
        let formers = renames.pairs().filter(|(former, renamed)| renamed.path(former).as_deref() == Some(table)).map(|(former, _)| former);
        let view = live.get(&Id { kind: Kind::View, path: table.to_owned() });
        let returning = view.and_then(|view| if let Detail::View(View { base: Some(base), .. }) = &view.detail { Some(base.path.as_str()) } else { None });
        chain!([table], formers, returning).find_map(|path| relations.get(path))
    }

    // --- [COPIES]

    async fn copy<'session>(&'session self, administrator: Session<'session>, replica: &Replica, cluster: &Cluster, roles: &BTreeSet<String>) -> Result<SchemaCopy<'session>, PostgresError> {
        let SchemaRequest { database, owner, roles: names, settings, .. } = &self.request;
        let session = replica.create(administrator, database, roles).await?;
        let configured = settings.map(|Settings { declared, undeclared }| {
            let resets = undeclared == UndeclaredSettings::Reset;
            let query = format!("SELECT coalesce(changes, '') AS changes FROM ({}) settled(unusable, changes) \\bind :settings {resets} \\gset\nBEGIN;\n:changes;\nCOMMIT;\n", settings::CHANGES);
            (query, format!("settings={}", serde_json::json!(declared)))
        });
        let (configuration, declared) = configured.unwrap_or_default();
        let names = names.iter().unique().map(|name| literal(name)).join(", ");
        let owned = format!(
            "SELECT format('CREATE ROLE %I', name) FROM unnest(ARRAY[{names}]) name WHERE NOT EXISTS (SELECT FROM pg_catalog.pg_roles WHERE rolname = name) \\gexec
ALTER ROLE :\"owner\" LOGIN CONNECTION LIMIT -1;
ALTER DATABASE :\"target\" OWNER TO :\"owner\";"
        );
        let prepared = replica.preparation(|extension| extension.is_creatable(&cluster.extensions));
        let variables = [format!("owner={owner}"), format!("target={database}"), declared];
        let variables = variables.iter().filter(|variable| !variable.is_empty()).flat_map(|variable| ["-v", variable]).collect_vec();
        session.psql(format!("{prepared};\n{configuration}{owned}").as_bytes(), &variables).await?;
        Ok(SchemaCopy { session, comparison: self })
    }
}

struct Evaluated {
    start: Catalog,
    outcome: Catalog,
    steps: Steps,
    rehearsal: Vec<RehearsedStep>,
    partitions: Partitions,
    limitations: Vec<Limitation>,
    version: Version,
    declared: BTreeSet<Id>,
    adopted: BTreeSet<Id>,
}

impl Evaluated {
    fn settled(state: &State, version: Version, partitions: Partitions, needed_versions: &BTreeSet<String>) -> Self {
        let live = &state.catalog;
        Self {
            start: live.clone(),
            outcome: live.clone().comparable(),
            steps: Steps { changes: Changes { compatibility: state.compatibility(needed_versions), target: live.digest(), ..Changes::default() }, .. },
            rehearsal: Vec::new(),
            partitions,
            limitations: Vec::new(),
            version,
            declared: BTreeSet::new(),
            adopted: BTreeSet::new(),
        }
    }
}

struct SchemaCopy<'run> {
    session: Session<'run>,
    comparison: &'run Comparison<'run>,
}

impl SchemaCopy<'_> {
    async fn catalog(&self) -> Result<Catalog, PostgresError> { self.session.read(self.comparison.environment.query().as_bytes()).await }

    async fn state(&self) -> Result<State, PostgresError> {
        let records = self.session.read(format!("BEGIN;\nSET LOCAL search_path = '';\n{};\nCOMMIT;\n", Records::QUERY).as_bytes()).await?;
        Ok(State { catalog: self.catalog().await?, records })
    }

    const fn owner(&self) -> Session<'_> { Session { user: self.comparison.request.owner, settings: &[MAINTENANCE_SETTINGS, RUN_SETTINGS], ..self.session } }

    async fn extend(&self, cluster: &Cluster) -> Result<(), PostgresError> {
        let changes = self.comparison.request.extensions.iter().filter(|extension| cluster.extensions.contains(&extension.name));
        self.session.psql(changes.map(ExtensionChange::statement).join(";\n").as_bytes(), &[]).await.map(drop)
    }

    // --- [DECLARATION]

    async fn declare(&self) -> Result<Catalog, PostgresError> {
        let Self { session, comparison } = self;
        let files = comparison.request.declaration.ordered().filter_map(Result::ok).map(|(path, bytes)| (path.display().to_string(), bytes)).collect_vec();
        let uploads = files.iter().map(|(name, bytes)| upload(&format!("{WORKING_DIRECTORY}/{name}"), bytes.as_slice())).collect_vec();
        session.psql(DECLARATION_EFFECTS.as_bytes(), &[]).await?;
        session.docker.upload(session.container, &uploads).await?;
        let (limits, restricted) = (limits(), format!("\\restrict {}", random_password().expose_secret()));
        let opened = files.iter().map(|(name, _)| format!("SELECT pg_catalog.set_config('declaration.file', {}, false)", literal(name))).collect_vec();
        let run = iter::zip(&opened, &files).flat_map(|(opened, (name, _))| ["-c", opened, "-f", name, "-c", "COMMIT", "-c", "SELECT \"folder effects\".end_file()"]);
        let owner = Session { user: comparison.request.owner, settings: &[&limits], ..*session };
        owner.psql(b"", &["-c", &restricted].into_iter().chain(run).collect_vec()).await?;
        let noted =
            session.read::<Vec<ForbiddenStatement>>(b"SELECT coalesce(jsonb_agg(effects ORDER BY place), '[]') FROM \"folder effects\".effects; DROP SCHEMA \"folder effects\" CASCADE;").await?;
        PostgresError::all(noted.into_iter().map(|ForbiddenStatement { path, statement, effect }| {
            DatabaseRefusal { database: comparison.request.database.to_owned(), reason: Refusal::SchemaStatement { path, statement, effect } }.into()
        }))?;
        self.catalog().await
    }

    async fn partitions(&self) -> Result<Partitions, PostgresError> {
        let declared = stream::iter(&self.comparison.environment.partitions).then(async |(name, partitioning)| {
            let observed = self.session.read_lines(format!("{} \\bind :table \\g\n", Table::QUERY).as_bytes(), &["-v", &format!("table={}", name.sql())]).await?;
            let table = Table::new(name, partitioning, observed.into_iter().next()).map_err(|refusal| self.comparison.refused(format_args!("declares partitions of `{name}`, which {refusal}")))?;
            Ok::<_, PostgresError>((name.clone(), PlannedPartitions::new(name, &table)))
        });
        let (partitions, refused): (BTreeMap<_, _>, Vec<_>) = declared.collect::<Vec<_>>().await.into_iter().partition_result();
        PostgresError::all(refused).map(|()| partitions)
    }

    // --- [REHEARSAL]

    async fn restore(&self, State { catalog, records }: &State, relations: &BTreeMap<String, Relation>) -> Result<(), PostgresError> {
        let creation = catalog.creation().map_err(|conflict| self.comparison.conflicting(conflict))?;
        let is_copied = |table: &str| catalog.get(&Id { kind: Kind::Table, path: table.to_owned() }).is_some_and(|held| held.origin != Origin::Managed);
        let hidden = relations.iter().filter(|(table, relation)| !relation.bounds.is_empty() && is_copied(table)).map(|(table, relation)| (table, &relation.bounds)).collect::<BTreeMap<_, _>>();
        let hidden = literal(&serde_json::json!(hidden).to_string());
        let restoring = chain!([SCHEMA.creation()], records.functions(), creation, [records.restoration()]).join(";\n");
        self.owner().psql(format!("{restoring};\n{REHEARSAL}\nCALL \"{REHEARSAL_SCHEMA}\".add_partitions({hidden});").as_bytes(), &[]).await?;
        let unusable = catalog.unusable_indexes().map(|id| literal(&id.path)).join(", ");
        self.session.psql(format!("UPDATE pg_catalog.pg_index SET indisvalid = false WHERE indexrelid = ANY(ARRAY[{unusable}]::regclass[])").as_bytes(), &[]).await?;
        let differences = catalog.changes(&self.catalog().await?.comparable(), &Retention { .. }).map_err(|conflict| self.comparison.conflicting(conflict))?;
        differences.is_empty().ok_or_else(|| self.comparison.refused(format_args!("could not be copied for the rehearsal of its schema change: {differences}")))
    }

    async fn run<'step>(&self, steps: impl IntoIterator<Item = &'step Step>, relations: &BTreeMap<String, Relation>) -> Result<Vec<RehearsedStep>, PostgresError> {
        let mut rehearsed = Vec::new();
        for step in steps {
            let statements = step.statements().join(";\n");
            let effects = format!("SELECT \"{REHEARSAL_SCHEMA}\".effects({})", literal(&serde_json::json!(step.effects()).to_string()));
            let run = match step {
                Step::Transaction { .. } | Step::Build { .. } => format!("BEGIN;\n{statements};\n{effects};\nCOMMIT"),
                Step::Alone { .. } | Step::IndexRemoval { .. } | Step::ConcurrentIndex { .. } | Step::Backfill { .. } => format!("{statements};\n{effects}"),
            };
            let rehearsing = self.owner().read_lines::<Vec<RehearsedEffect>>(format!("CALL \"{REHEARSAL_SCHEMA}\".open_step();\n{run};\n").as_bytes(), &[]).await;
            let printed = rehearsing.map_err(|failure| self.comparison.refused(format_args!("cannot take `{step}`, which fails on a copy without rows: {}", Report::new(failure))))?;
            let extent = |RehearsedEffect { effect, origin }| {
                let bytes = origin.and_then(|name| relations.get(&name)?.bytes(effect.work));
                Extent { effect, bytes }
            };
            let extents = printed.into_iter().flatten().filter(|_| !self.comparison.is_new()).map(extent).collect();
            rehearsed.push(RehearsedStep { extents, reached: self.state().await?.stage() });
        }
        Ok(rehearsed)
    }

    async fn judge(&self, judgements: &[Judgement]) -> Result<(), PostgresError> {
        let session = Session { settings: &[MAINTENANCE_SETTINGS, RUN_SETTINGS, &[("search_path", "")]], ..self.owner() };
        for Judgement { column, statements } in judgements {
            let judged = session.psql(format!("BEGIN;\n{};\nROLLBACK;", statements.join(";\n")).as_bytes(), &[]).await;
            judged.map_err(|failure| self.comparison.refused(format_args!("cannot keep {column} equal to its new name: {}", Report::new(failure))))?;
        }
        Ok(())
    }
}

// --- [OPERATIONS] ----------------------------------------------------------------------

fn unread(database: &str, failure: &PostgresError) -> PostgresError { PostgresError::refused(format_args!("database `{database}`"), Report::new(failure)) }

// --- [PLANNING]

impl Evaluation<'_> {
    async fn compare<'plan>(&self, changed: Vec<(Comparison<'plan>, Observation)>, settings: &BTreeMap<String, String>, free_bytes: Option<u64>) -> Vec<(&'plan str, Result<Approved, PostgresError>)> {
        let databases = changed.iter().map(|(comparison, _)| comparison.request.database).collect_vec();
        let comparing = async {
            let image = self.docker.acquire(self.image, None).await?.id.to_string();
            let proposing = async |administrator: Session<'_>| {
                let approved = stream::iter(changed).then(async |(comparison, observation)| (comparison.request.database, comparison.propose(administrator, observation, free_bytes).await));
                Ok(approved.collect::<Vec<_>>().await)
            };
            Box::pin(TemporaryServer { image: &image, settings, storage: Storage::Memory }.with_server(self.docker, self.namespace, proposing)).await
        };
        match comparing.await {
            Ok(approved) => approved,
            Err(failure) => databases.into_iter().map(|database| (database, Err(unread(database, &failure)))).collect(),
        }
    }
}

impl Server<'_> {
    pub(crate) async fn propose<'plan>(&self, requests: Vec<SchemaRequest<'plan>>, free_bytes: Option<u64>) -> BTreeMap<&'plan str, Result<Option<Approved>, PostgresError>> {
        if requests.is_empty() {
            return BTreeMap::new();
        }
        let settings = match self.with_cluster(self.administrator.database, None, async |connection| self.evaluation_settings(connection).await).await {
            Ok(settings) => settings,
            Err(failure) => return requests.into_iter().map(|SchemaRequest { database, .. }| (database, Err(unread(database, &failure)))).collect(),
        };
        let observing = stream::iter(requests).map(async |request| {
            let comparison = Comparison::new(request, self.reserved_schemas, &settings);
            let source = if comparison.is_new() { "template1" } else { comparison.request.database };
            let observation = self.with_cluster(source, None, async |connection| comparison.observe(connection).await).await;
            (comparison, observation)
        });
        let observed = observing.buffered(self.concurrency.get()).collect::<Vec<_>>().await;
        let (changed, settled): (Vec<_>, Vec<_>) = observed.into_iter().partition_map(|(comparison, observation)| match observation {
            Ok(Either::Right(observation)) => Either::Left((comparison.request.evaluation, (comparison, observation))),
            Ok(Either::Left(settled)) => Either::Right((comparison.request.database, Ok(settled))),
            Err(failure) => Either::Right((comparison.request.database, Err(failure))),
        });
        let images = changed.into_iter().into_group_map_by(|(evaluation, _)| evaluation.image.to_string()).into_values();
        let comparing = stream::iter(images.filter_map(|changed| Some((changed.first()?.0, changed)))).then(async |(evaluation, changed)| {
            let changed = changed.into_iter().map(|(_, observed)| observed).collect();
            evaluation.compare(changed, &settings, free_bytes).await
        });
        let compared = comparing.collect::<Vec<_>>().await.into_iter().flatten().map(|(database, approved)| (database, approved.map(Some)));
        settled.into_iter().chain(compared).collect()
    }

    async fn evaluation_settings(&self, connection: &mut PgConnection) -> Result<BTreeMap<String, String>, PostgresError> {
        const CAPACITY: &str = "SELECT jsonb_object_agg(name, setting) FROM pg_catalog.pg_settings WHERE name IN ('max_connections', 'max_locks_per_transaction', 'max_prepared_transactions')";
        match self.hosting {
            Hosting::SelfHosted { .. } => configuration::configured_settings(connection).await,
            Hosting::Managed => Ok(sqlx::query_scalar::<_, Json<_>>(CAPACITY).fetch_one(connection).await?.0),
        }
    }
}
