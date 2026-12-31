use core::{fmt::Display, iter};
use std::collections::{BTreeMap, BTreeSet};
use std::{error::Report, path::PathBuf};

use bytesize::ByteSize;
use futures::future::OptionFuture;
use futures::stream::{self, StreamExt};
use itertools::{Either, Itertools, chain};
use nonempty_collections::NEVec;
use secrecy::ExposeSecret;
use serde::Deserialize;
use sqlx::{PgConnection, types::Json};
use zirbana_docker::ProjectClient;
use zirbana_registry::PinnedImage;

use super::manifest::{self, Replica};
use super::programs::{Session, TemporaryServer, WORKING_DIRECTORY, limits};
use super::{containers::Storage, containers::upload};
use crate::configuration;
use crate::databases::{self, Refusal, Settings, Subject, UndeclaredSettings, settings};
use crate::errors::PostgresError;
use crate::extensions::ExtensionChange;
use crate::installation::QualifiedName;
use crate::partitions::{self, Partitioning, Table};
use crate::roles::random_password;
use crate::schema::catalog::{Catalog, Compatibility, Detail, Id, Kind, Origin, Scope, View, Work};
use crate::schema::changes::{Changes, Conflict, Disposition, Effect, Mode, Retention, Step};
use crate::schema::execution::{Approved, Environment, Proposal, RUN_SETTINGS, Review, Space, State};
use crate::schema::installation::{self, Installation};
use crate::schema::renames::{Judgement, Limitation, Transition};
use crate::schema::versions::{Records, SCHEMA};
use crate::schema::{Declaration, digest};
use crate::server::{Hosting, LOGIN_SETTINGS, SESSION_SETTINGS, Server, identifier, literal};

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
    pub docker: &'run ProjectClient,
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

#[derive(Deserialize)]
struct Live {
    major: i32,
    is_standby: bool,
    foreign_objects: BTreeMap<Id, Holder>,
    relations: BTreeMap<String, Relation>,
}

struct Observation<'run> {
    state: State,
    replica: Replica,
    installation: Vec<String>,
    tables: Vec<Table<'run>>,
    live: Live,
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
    effect: databases::Effect,
}

// --- [ENVIRONMENTS]

impl Environment {
    pub(crate) async fn observe(&self, connection: &mut PgConnection) -> Result<(State, String), PostgresError> { self.read(connection, false).await.map(|(state, _, basis)| (state, basis)) }

    async fn read(&self, connection: &mut PgConnection, is_template: bool) -> Result<(State, Replica, String), PostgresError> {
        let state = State::read_within(&mut *connection, self.scope.clone()).await?;
        let replica = Replica::read(connection, manifest::Scope { is_template, .. }).await?;
        let extensions = replica.extensions.iter().map(|extension| &extension.create).collect_vec();
        let basis = digest([serde_json::json!([self.inputs, replica.create, replica.prepare, extensions]).to_string(), state.catalog.digest()]);
        Ok((state, replica, basis))
    }

    fn reading(&self, query: &str) -> String { format!("BEGIN;\n{};\n{query};\nCOMMIT;\n", self.scope) }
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
        let tables = partitions.keys().map(QualifiedName::sql).collect_vec();
        let scope = Scope { reserved: &[reserved_schemas, &[REHEARSAL_SCHEMA]].concat(), partitioned: &tables.iter().map(String::as_str).collect_vec(), .. };
        Self { request, environment: Environment { scope: scope.settings(), partitions: partitions.clone(), inputs } }
    }

    fn is_new(&self) -> bool { self.request.existence == Existence::New }

    const fn is_pending(&self) -> bool { !self.request.extensions.is_empty() || self.request.settings.is_some() }

    fn refused(&self, reason: impl Display) -> PostgresError { PostgresError::refused(format_args!("database `{}`", self.request.database), reason) }

    fn conflicting(&self, conflict: Conflict) -> PostgresError { PostgresError::Conflict { subject: format!("database `{}`", self.request.database), conflict: Box::new(conflict) } }

    // --- [OBSERVATION]

    async fn observe(&self, connection: &mut PgConnection) -> Result<Either<Option<Approved>, Observation<'run>>, PostgresError> {
        let Json(live) = sqlx::query_scalar::<_, Json<Live>>(include_str!("schema/observation.sql")).bind(SCHEMA.name).fetch_one(&mut *connection).await?;
        (!live.is_standby).ok_or_else(|| self.refused("stands on a standby, which takes no change of a schema. Use the address of its primary"))?;
        let records = Id { kind: Kind::Schema, path: SCHEMA.name.to_owned() };
        self.permitted(live.foreign_objects.get_key_value(&records).filter(|(_, holder)| !holder.admits))?;
        let (state, replica, basis) = self.environment.read(&mut *connection, self.is_new()).await?;
        let Declaration { partitions, needed_versions, .. } = self.request.declaration;
        let mut tables = Vec::new();
        for (name, partitioning) in partitions {
            tables.extend(Table::read(&mut *connection, name, partitioning).await?);
        }
        match state.settled(&self.request.declaration.digest(), &basis, needed_versions).filter(|_| !self.is_pending()) {
            Some(_) => {
                let is_missing = tables.iter().any(|table| !table.missing().is_empty());
                let unchanged = is_missing.then(|| self.unchanged(&state, &tables, state.compatibility(needed_versions)));
                Ok(Either::Left(unchanged.map(|proposal| self.approve(proposal, state, None, None)).transpose()?))
            }
            None => {
                let Installation { statements: installation, .. } = installation::plan(&mut *connection, &SCHEMA).await?;
                Ok(Either::Right(Observation { state, replica, installation, tables, live }))
            }
        }
    }

    // --- [PROPOSAL]

    async fn propose(&self, administrator: Session<'_>, observation: Observation<'_>, free_bytes: Option<u64>) -> Result<Approved, PostgresError> {
        let cluster = administrator.read::<Cluster>(CLUSTER).await?;
        let Live { major, foreign_objects, relations, .. } = &observation.live;
        let unlike = || self.refused(format_args!("runs on PostgreSQL {major}, where the image that evaluates its schema has {}", cluster.major));
        (*major == cluster.major).ok_or_else(unlike)?;
        let evaluating = Box::pin(self.evaluate(administrator, &cluster, &observation)).await;
        let (proposal, declared) = evaluating.map_err(|failure| self.unevaluated(failure, &observation.replica, &cluster.extensions))?;
        self.permitted(self.foreign_objects(foreign_objects, &declared, &proposal.dispositions))?;
        let observed = |table: &str| self.observed(relations, &observation.state.catalog, table);
        let filled = proposal.steps.iter().filter_map(|step| if let Mode::Backfill { relation, columns } = &step.mode { Some((relation, columns, observed(relation)?)) } else { None });
        let filled = filled.collect_vec();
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
        let measured = |effect: Effect| Effect { bytes: observed(&effect.relation).and_then(|relation| relation.bytes(effect.work)), ..effect };
        let steps = proposal.steps.into_iter().map(|step| Step { effects: step.effects.into_iter().map(measured).collect(), ..step }).collect();
        let Observation { state, installation, .. } = observation;
        self.approve(Proposal { live: state.catalog.digest(), installation, steps, fired_triggers, ..proposal }, state, Some(declared), free_bytes)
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

    fn unchanged<'table>(&self, state: &State, tables: impl IntoIterator<Item = &'table Table<'table>>, compatibility: BTreeMap<String, Compatibility>) -> Proposal {
        let (live, tables) = (state.catalog.digest(), tables.into_iter().collect_vec());
        let excess = |table: &&Table<'_>| match table.excess()? {
            partitions::Refusal::Locks { needed, available } => Some(Limitation::Locks { table: table.name.clone(), needed, available }),
            partitions::Refusal::Absent | partitions::Refusal::Unpartitioned | partitions::Refusal::Key { .. } | partitions::Refusal::DefaultPartition => None,
        };
        Proposal {
            database: self.request.database.to_owned(),
            version: self.request.declaration.digest(),
            is_new: self.is_new(),
            live: live.clone(),
            target: live,
            stages: vec![state.stage(&state.records.excluded)],
            compatibility,
            partitions: tables.iter().flat_map(|table| table.missing()).map(|partition| (partition.name.to_string(), partition.to_string())).collect(),
            limitations: tables.iter().filter_map(excess).collect(),
            ..
        }
    }

    fn approve(&self, proposal: Proposal, state: State, declared: Option<Catalog>, free_bytes: Option<u64>) -> Result<Approved, PostgresError> {
        let SchemaRequest { database, owner, declaration, .. } = &self.request;
        let Declaration { needed_versions, former_versions, limits, allowed_hazards, reviewed, .. } = *declaration;
        let serves = |version: &String| {
            let known = state.records.interface(version).zip(declared.as_ref()).filter(|_| !proposal.compatibility.contains_key(version));
            known.is_none_or(|(known, declared)| matches!(known.compatibility(&declared.interface(), const { &BTreeSet::new() }), Compatibility::Compatible { .. }))
        };
        let is_followed = match reviewed {
            None | Some(Review::Files) => true,
            Some(Review::Unchanged) => proposal.steps.is_empty() && !proposal.is_new,
            Some(Review::Changes(reviewed)) => {
                let is_same = proposal.version == declaration.digest() && proposal.installation.iter().all(|statement| reviewed.installation.contains(statement));
                is_same && (proposal.is_new || !self.is_new()) && needed_versions.iter().all(serves)
            }
        };
        is_followed.ok_or_else(|| self.refused("has schema changes that differ from the review"))?;
        let position = proposal.position(&state).ok_or_else(|| self.refused("changed after its schema was compared with the declared one"))?;
        let space = Space::new(proposal.steps.iter().skip(position.saturating_sub(1)));
        let approved = allowed_hazards.iter().chain(state.records.versions.values().flat_map(|version| &version.approved)).collect::<BTreeSet<_>>();
        let unapproved = NEVec::try_from_vec(proposal.hazards.iter().filter(|hazard| !approved.contains(hazard)).cloned().collect());
        unapproved.map_or(Ok(()), |hazards| Err(PostgresError::Hazards { database: (*database).to_owned(), hazards }))?;
        free_bytes.filter(|&free| free < space.needed_bytes).map_or(Ok(()), |free| {
            Err(self.refused(format_args!("needs at least {} to change its schema, where {} are free", ByteSize(space.needed_bytes).display().iec(), ByteSize(free).display().iec())))
        })?;
        Ok(Approved {
            proposal: Proposal { space, ..proposal },
            owner: (*owner).to_owned(),
            limits,
            environment: self.environment.clone(),
            records: state.records,
            declared,
            needed_versions: needed_versions.clone(),
            former_versions: former_versions.clone(),
        })
    }

    async fn evaluate(&self, administrator: Session<'_>, cluster: &Cluster, observation: &Observation<'_>) -> Result<(Proposal, Catalog), PostgresError> {
        let copy = self.copy(administrator, &observation.replica, cluster, &cluster.roles).await?;
        copy.extend(cluster).await?;
        let (declared, tables) = (copy.declare().await?, copy.tables().await?);
        let proposal = match self.request.declaration.reviewed {
            Some(Review::Changes(reviewed)) => Proposal::clone(reviewed),
            Some(Review::Files | Review::Unchanged) | None => {
                administrator.psql(format!("DROP DATABASE {} WITH (FORCE)", identifier(self.request.database)).as_bytes(), &[]).await?;
                self.rehearse(administrator, cluster, observation, &declared, &tables).await?
            }
        };
        Ok((proposal, declared))
    }

    async fn rehearse(&self, administrator: Session<'_>, cluster: &Cluster, observation: &Observation<'_>, declared: &Catalog, tables: &[Table<'_>]) -> Result<Proposal, PostgresError> {
        let Observation { state: observed, replica, live, .. } = observation;
        let records = &observed.records;
        let Declaration { renames, needed_versions, reviewed, .. } = self.request.declaration;
        let copy = self.copy(administrator, replica, cluster, &replica.roles.keys().chain(&cluster.roles).cloned().collect()).await?;
        let goes_on = matches!(reviewed, Some(Review::Files)) && !self.is_new();
        let first = OptionFuture::from(goes_on.then(|| copy.catalog())).await.transpose()?;
        let catalog = first.as_ref().unwrap_or(&observed.catalog);
        copy.restore(catalog, records, &live.relations).await?;
        copy.extend(cluster).await?;
        let start = if self.is_pending() { copy.catalog().await?.with_external(catalog) } else { catalog.clone() };
        let due = Transition { live: &start, declared, renames, records, needed: needed_versions }.due()?;
        let before = copy.run(&due.before, |state| state).await?;
        copy.judge(&due.judgements).await?;
        let prepared = if due.before.is_empty() { start.clone() } else { copy.catalog().await?.with_external(&start) };

        let is_adopted = |id: &Id| declared.get(id).is_none() && prepared.get(id).is_some_and(|object| object.origin != Origin::Managed);
        let adopts = self.request.existence == Existence::Adopted && records.versions.is_empty();
        let adopted = prepared.ids().filter(|id| adopts && is_adopted(id)).cloned().collect::<BTreeSet<_>>();
        let excluded = &records.excluded | &adopted;
        let retention = Retention { versions: &records.interfaces(needed_versions), excluded: &excluded, renamed: &due.renamed };
        let changes = prepared.changes(declared, &retention).map_err(|conflict| self.conflicting(conflict))?;
        let following = copy.run(changes.steps.iter().chain(&due.after), |state| state.stage(&excluded)).await?;
        let before = before.into_iter().map(|(step, state)| (step, state.stage(&excluded)));
        let (steps, reached): (Vec<_>, Vec<_>) = before.chain(following).unzip();
        let outcome = copy.catalog().await?;
        let is_kept = |(id, disposition): (&Id, &Disposition)| matches!(disposition, Disposition::Compatibility | Disposition::Deferred { .. }) && outcome.get(id).is_some();
        let tables = tables.iter().chain(&observation.tables).map(|table| (table.name, table)).collect::<BTreeMap<_, _>>();
        let compatibility = needed_versions.iter().map(|version| (version.clone(), Compatibility::Unrecorded)).chain(changes.compatibility).collect();
        let planned = self.unchanged(observed, tables.into_values(), compatibility);
        let kept_for = if changes.dispositions.iter().any(is_kept) { needed_versions.clone() } else { BTreeSet::new() };
        Ok(Proposal {
            target: changes.target,
            steps,
            stages: chain!([catalog, &start].map(|catalog| records.stage(catalog, &excluded)), reached).collect(),
            hazards: changes.hazards,
            dispositions: changes.dispositions,
            kept_for,
            adopted,
            limitations: due.limitations.into_iter().chain(planned.limitations).collect(),
            ..planned
        })
    }

    fn foreign_objects<'schema>(
        &'schema self,
        foreign: &'schema BTreeMap<Id, Holder>,
        declared: &'schema Catalog,
        dispositions: &'schema BTreeMap<Id, Disposition>,
    ) -> impl Iterator<Item = (&'schema Id, &'schema Holder)> {
        let renames = self.request.declaration.renames;
        let holds_declared = |schema: &Id| declared.ids().any(|id| id.path.strip_prefix(schema.path.as_str()).is_some_and(|rest| rest.starts_with('.')));
        let is_changed = move |id: &Id| match dispositions.get(id) {
            Some(disposition) => *disposition != Disposition::Excluded,
            None => declared.get(id).is_some() || renames.target(&id.path).is_some() || id.kind == Kind::Schema && holds_declared(id),
        };
        foreign.iter().filter(move |(id, holder)| is_changed(id) && (!holder.admits || dispositions.get(*id) == Some(&Disposition::Dropped)))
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
        let (configuration, declared) = configured.unzip();
        let names = names.iter().unique().map(|name| literal(name)).join(", ");
        let owned = format!(
            "SELECT format('CREATE ROLE %I', name) FROM unnest(ARRAY[{names}]) name WHERE NOT EXISTS (SELECT FROM pg_catalog.pg_roles WHERE rolname = name) \\gexec
ALTER ROLE {owner} LOGIN CONNECTION LIMIT -1;
ALTER DATABASE {} OWNER TO {owner};",
            identifier(database),
            owner = identifier(owner)
        );
        let prepared = replica.preparation(|extension| extension.is_creatable(&cluster.extensions));
        let variables = declared.iter().flat_map(|declared| ["-v", declared]).collect_vec();
        session.psql(format!("{prepared};\n{}{owned}", configuration.unwrap_or_default()).as_bytes(), &variables).await?;
        Ok(SchemaCopy { session, comparison: self })
    }
}

struct SchemaCopy<'run> {
    session: Session<'run>,
    comparison: &'run Comparison<'run>,
}

impl SchemaCopy<'_> {
    async fn catalog(&self) -> Result<Catalog, PostgresError> { self.session.read(self.comparison.environment.reading(Catalog::QUERY).as_bytes()).await }

    async fn state(&self) -> Result<State, PostgresError> {
        let query = format!("SELECT json_build_object('catalog', ({}), 'records', ({}))", Catalog::QUERY, Records::QUERY);
        self.session.read(self.comparison.environment.reading(&query).as_bytes()).await
    }

    async fn difference(&self, catalog: &Catalog) -> Result<Changes, PostgresError> {
        self.catalog().await?.changes(&catalog.comparable(), &Retention { .. }).map_err(|conflict| self.comparison.conflicting(conflict))
    }

    const fn owner(&self) -> Session<'_> { Session { user: self.comparison.request.owner, settings: &[SESSION_SETTINGS, LOGIN_SETTINGS, RUN_SETTINGS], ..self.session } }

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
        let subject = Subject::Database(comparison.request.database.to_owned());
        let refused = noted.into_iter().map(|ForbiddenStatement { path, statement, effect }| Refusal::SchemaStatement { path, statement, effect });
        PostgresError::all(refused.map(|reason| PostgresError::Refusal { subject: subject.clone(), reason }))?;
        self.catalog().await
    }

    async fn tables(&self) -> Result<Vec<Table<'_>>, PostgresError> {
        let declared = stream::iter(self.comparison.request.declaration.partitions).then(async |(name, partitioning)| {
            let observed = self.session.read_lines(format!("{} \\bind :table \\g\n", Table::QUERY).as_bytes(), &["-v", &format!("table={}", name.sql())]).await?;
            Table::new(name, partitioning, observed.into_iter().next()).map_err(|refusal| self.comparison.refused(format_args!("declares partitions of `{name}`, which {refusal}")))
        });
        let (tables, refused): (Vec<_>, Vec<_>) = declared.collect::<Vec<_>>().await.into_iter().partition_result();
        PostgresError::all(refused).map(|()| tables)
    }

    // --- [REHEARSAL]

    async fn restore(&self, catalog: &Catalog, records: &Records, relations: &BTreeMap<String, Relation>) -> Result<(), PostgresError> {
        let created = self.difference(catalog).await?;
        let is_copied = |table: &str| catalog.get(&Id { kind: Kind::Table, path: table.to_owned() }).is_some_and(|held| held.origin != Origin::Managed);
        let hidden = relations.iter().filter(|(table, relation)| !relation.bounds.is_empty() && is_copied(table)).map(|(table, relation)| (table, &relation.bounds)).collect::<BTreeMap<_, _>>();
        let hidden = literal(&serde_json::json!(hidden).to_string());
        let restoring = chain!([SCHEMA.creation()], records.functions(), created.statements().cloned(), catalog.restoration(), [records.restoration()]).join(";\n");
        self.owner().psql(format!("{restoring};\n{REHEARSAL}\nCALL \"{REHEARSAL_SCHEMA}\".add_partitions({hidden});").as_bytes(), &[]).await?;
        let (copy, unusable) = (self.catalog().await?, catalog.unusable_indexes().map(|id| literal(&id.path)).join(", "));
        let unusable = format!("UPDATE pg_catalog.pg_index SET indisvalid = false WHERE indexrelid = ANY(ARRAY[{unusable}]::regclass[])");
        self.session.psql(catalog.inherited_names(&copy).chain([unusable]).join(";\n").as_bytes(), &[]).await?;
        let left = self.difference(catalog).await?;
        left.is_empty().ok_or_else(|| self.comparison.refused(format_args!("could not be copied for the rehearsal of its schema change: {left}")))
    }

    async fn run<'step, Reached>(&self, steps: impl IntoIterator<Item = &'step Step>, reached: impl Fn(State) -> Reached) -> Result<Vec<(Step, Reached)>, PostgresError> {
        let mut rehearsed = Vec::new();
        for step in steps {
            let statements = step.statements.join(";\n");
            let effects = format!("SELECT \"{REHEARSAL_SCHEMA}\".effects({})", literal(&serde_json::json!(step.effects).to_string()));
            let run = match step.mode {
                Mode::Transaction(_) | Mode::Build => format!("BEGIN;\n{statements};\n{effects};\nCOMMIT"),
                Mode::Alone | Mode::Index(_) | Mode::Backfill { .. } => format!("{statements};\n{effects}"),
            };
            let rehearsing = self.owner().read_lines::<Vec<Effect>>(format!("CALL \"{REHEARSAL_SCHEMA}\".open_step();\n{run};\n").as_bytes(), &[]).await;
            let printed = rehearsing.map_err(|failure| self.comparison.refused(format_args!("cannot take `{step}`, which fails on a copy without rows: {}", Report::new(failure))))?;
            let effects = printed.into_iter().flatten().filter(|_| !self.comparison.is_new()).collect();
            rehearsed.push((Step { effects, ..step.clone() }, reached(self.state().await?)));
        }
        Ok(rehearsed)
    }

    async fn judge(&self, judgements: &[Judgement]) -> Result<(), PostgresError> {
        let session = Session { settings: &[SESSION_SETTINGS, LOGIN_SETTINGS, RUN_SETTINGS, &[("search_path", "")]], ..self.owner() };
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
    async fn compare<'plan>(
        &self,
        changed: Vec<(Comparison<'plan>, Observation<'_>)>,
        settings: &BTreeMap<String, String>,
        free_bytes: Option<u64>,
    ) -> Vec<(&'plan str, Result<Approved, PostgresError>)> {
        let databases = changed.iter().map(|(comparison, _)| comparison.request.database).collect_vec();
        let comparing = async {
            let image = self.docker.acquire(self.image, None).await?.id.to_string();
            let proposing = async |administrator: Session<'_>| {
                let approved = stream::iter(changed).then(async |(comparison, observation)| (comparison.request.database, comparison.propose(administrator, observation, free_bytes).await));
                Ok(approved.collect::<Vec<_>>().await)
            };
            Box::pin(TemporaryServer { image: &image, settings, storage: Storage::Memory }.with_server(self.docker, proposing)).await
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
        let settings = match self.with_cluster(self.administrator.database, async |connection| self.evaluation_settings(connection).await).await {
            Ok(settings) => settings,
            Err(failure) => return requests.into_iter().map(|SchemaRequest { database, .. }| (database, Err(unread(database, &failure)))).collect(),
        };
        let observing = stream::iter(requests).map(async |request| {
            let comparison = Comparison::new(request, self.reserved_schemas, &settings);
            let source = if comparison.is_new() { "template1" } else { comparison.request.database };
            let observation = self.with_cluster(source, async |connection| comparison.observe(connection).await).await;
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
