use core::{fmt::Display, iter};
use std::collections::{BTreeMap, BTreeSet};
use std::{error::Report, path::PathBuf};

use bytesize::ByteSize;
use futures::stream::{self, StreamExt};
use itertools::{Either, Itertools, chain};
use nonempty_collections::NEVec;
use secrecy::ExposeSecret;
use serde::Deserialize;
use sqlx::{PgConnection, types::Json};
use zirbana_docker::ProjectClient;
use zirbana_registry::PinnedImage;

use super::manifest::{self, Capabilities, Replica};
use super::programs::{Session, WORKING_DIRECTORY, limits, with_server};
use super::{containers::Storage, containers::upload};
use crate::configuration;
use crate::databases::{self, Acquisition, DatabaseChange, DatabaseSpec, Refusal, ServerPlan, ServerSpec, Settings, Subject, UndeclaredSettings, settings};
use crate::errors::PostgresError;
use crate::extensions::ExtensionChange;
use crate::installation::QualifiedName;
use crate::partitions::{self, Partitioning, Table};
use crate::roles::{Login, random_password};
use crate::schema::catalog::{Catalog, Compatibility, Detail, Holder, Id, Kind, Origin, Scope, View, Work};
use crate::schema::changes::names::renames;
use crate::schema::changes::{Blocks, Changes, Conflict, Disposition, Effect, Mode, Retention, Step};
use crate::schema::execution::{Approved, Environment, Proposal, RUN_SETTINGS, Review};
use crate::schema::renames::Limitation;
use crate::schema::versions::{Records, SCHEMA, State};
use crate::schema::{Declaration, digest, sql, version};
use crate::server::{Hosting, LOGIN_SETTINGS, SESSION_SETTINGS, Server, identifier, literal};

// --- [VALUES] --------------------------------------------------------------------------

const DECLARATION_EFFECTS: &str = include_str!("schema/declaration_effects.sql");
const REHEARSAL_SCHEMA: &str = "schema rehearsal";

// --- [TYPES] ---------------------------------------------------------------------------

#[derive(Debug, Clone, Copy)]
pub struct Evaluation<'run> {
    pub docker: &'run ProjectClient,
    pub image: &'run PinnedImage,
}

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
struct Live {
    major: u16,
    is_standby: bool,
    records: BTreeMap<Id, Holder>,
    relations: BTreeMap<String, Relation>,
}

struct Observation {
    state: State,
    replica: Replica,
    settings: BTreeMap<String, String>,
    installation: Vec<String>,
    tables: Vec<Table>,
    live: Live,
}

#[derive(Deserialize)]
struct ForbiddenStatement {
    path: PathBuf,
    statement: String,
    effect: databases::Effect,
}

struct Comparison<'spec> {
    database: DatabaseSpec<'spec>,
    declaration: Declaration<'spec>,
    login: Login<'spec>,
    environment: Environment,
    extensions: Vec<ExtensionChange>,
    settings: Option<Settings<'spec>>,
    is_new: bool,
}

impl<'spec> Comparison<'spec> {
    fn new(database: DatabaseSpec<'spec>, spec: &ServerSpec<'spec>, plan: &ServerPlan<'spec, Declaration<'spec>>, &Server { hosting, reserved_schemas, .. }: &Server<'_>) -> Option<Self> {
        let (contents, planned) = (database.contents()?, plan.databases.get(database.name)?);
        let declaration = planned.schema?;
        let (user, Declaration { evaluation, renames, partitions, .. }) = (database.roles.owner.as_str(), declaration);

        let inputs = serde_json::json!([Catalog::QUERY, DECLARATION_EFFECTS, SCHEMA.declaration, evaluation.image.digest, reserved_schemas, renames, partitions.iter().collect_vec()]);
        let reserved = reserved_schemas.iter().chain(&[REHEARSAL_SCHEMA]).map(|&schema| schema.to_owned()).collect();
        let scope = Scope { reserved, partitioned: partitions.keys().map(QualifiedName::sql).collect(), .. };
        let environment = Environment { hosting, scope, inputs: digest([inputs.to_string()]) };

        let is_drifted = plan.observed.databases.get(database.name).is_some_and(|current| current.setting_changes.is_some());
        let configures = is_drifted || planned.changes.iter().any(|change| matches!(change, DatabaseChange::Configure(_)));
        Some(Self {
            database,
            declaration,
            login: Login { user, password: spec.credentials.get(user)? },
            environment,
            extensions: plan.observed.extension_changes.get(database.name).cloned().unwrap_or_default(),
            settings: configures.then(|| contents.configuration()),
            is_new: planned.is_created(),
        })
    }

    const fn is_pending(&self) -> bool { !self.extensions.is_empty() || self.settings.is_some() }

    fn refused(&self, reason: impl Display) -> PostgresError { PostgresError::refused(format_args!("database `{}`", self.database.name), reason) }
    fn conflicting(&self, conflict: Conflict) -> PostgresError { PostgresError::Conflict { subject: format!("database `{}`", self.database.name), conflict: Box::new(conflict) } }

    async fn observe(&self, connection: &mut PgConnection) -> Result<Either<Option<Approved<'spec>>, Observation>, PostgresError> {
        let Json(live) = sqlx::query_scalar::<_, Json<Live>>(include_str!("schema/observation.sql")).bind(SCHEMA.name).bind(self.is_new).fetch_one(&mut *connection).await?;
        (!live.is_standby).ok_or_else(|| self.refused("stands on a standby, which takes no change of a schema. Use the address of its primary"))?;
        self.permitted(&live.records, |_, _| true)?;
        let (state, replica, settings, basis) = self.environment.read(&mut *connection, self.is_new).await?;
        let Declaration { partitions, needed_versions, .. } = self.declaration;
        let mut tables = Vec::new();
        for (name, partitioning) in partitions {
            tables.extend(Table::read(&mut *connection, name, partitioning).await?);
        }
        match state.settled(&version(self.declaration.files), &basis, needed_versions).filter(|_| !self.is_pending()) {
            Some(_) => {
                let is_missing = tables.iter().any(|table| !table.missing.is_empty());
                Ok(Either::Left(is_missing.then(|| self.approved(self.unchanged(&state, &tables, state.compatibility(needed_versions)), &state, None))))
            }
            None => {
                let installation = if self.is_new { vec![SCHEMA.creation()] } else { SCHEMA.plan(&mut *connection).await?.statements };
                Ok(Either::Right(Observation { state, replica, settings, installation, tables, live }))
            }
        }
    }

    async fn propose(&self, administrator: Session<'_>, observation: &Observation, free_bytes: Option<u64>) -> Result<Approved<'spec>, PostgresError> {
        let cluster = administrator.read::<Capabilities>(Capabilities::QUERY.as_bytes()).await?;
        let Observation { state, replica, installation, live, .. } = observation;
        let unlike = || self.refused(format_args!("runs on PostgreSQL {}, where the image that evaluates its schema has {}", live.major, cluster.major));
        (live.major == cluster.major).ok_or_else(unlike)?;
        let evaluating = Box::pin(self.evaluate(administrator, &cluster, observation)).await;
        let (proposal, declared) = evaluating.map_err(|failure| self.unevaluated(failure, replica, &cluster.extensions))?;
        let Declaration { files, renames, allowed_hazards, needed_versions, reviewed, .. } = self.declaration;

        let interface = declared.interface();
        let serves = |needed: &String| {
            let known = state.records.interface(needed).filter(|_| !proposal.compatibility.contains_key(needed));
            known.is_none_or(|known| matches!(known.compatibility(&interface), Compatibility::Compatible { .. }))
        };
        let is_followed = match reviewed {
            None | Some(Review::Files) => true,
            Some(Review::Unchanged) => proposal.steps.is_empty() && !proposal.is_new,
            Some(Review::Changes(_)) => {
                let is_installing = proposal.is_new || !self.is_new && installation.iter().all(|statement| proposal.installation.contains(statement));
                proposal.version == version(files) && is_installing && needed_versions.iter().all(serves)
            }
        };
        is_followed.ok_or_else(|| self.refused("has schema changes that differ from the review"))?;

        let holds_declared = |schema: &Id| declared.ids().any(|id| id.path.strip_prefix(schema.path.as_str()).is_some_and(|rest| rest.starts_with('.')));
        let is_changed = |id: &Id| declared.get(id).is_some() || renames.target(&id.path).is_some() || id.kind == Kind::Schema && holds_declared(id);
        self.permitted(&state.catalog.foreign, |id, holder| match proposal.dispositions.get(id) {
            Some(Disposition::Excluded) => false,
            Some(Disposition::Dropped) => true,
            Some(Disposition::Compatibility | Disposition::Deferred { .. } | Disposition::Relaxed) => !holder.admits,
            None => !holder.admits && is_changed(id),
        })?;

        let approved = self.approved(self.measured(proposal, observation)?, state, Some(declared));
        let needed_bytes = peak_bytes(approved.steps.iter().skip(approved.position(state)?.saturating_sub(1)));
        let allowed = allowed_hazards.iter().chain(approved.records.versions.values().flat_map(|version| &version.approved)).collect::<BTreeSet<_>>();
        let unapproved = NEVec::try_from_vec(approved.hazards.iter().filter(|hazard| !allowed.contains(hazard)).cloned().collect());
        unapproved.map_or(Ok(()), |hazards| Err(PostgresError::Hazards { database: self.database.name.to_owned(), hazards }))?;
        free_bytes.filter(|&free| free < needed_bytes).map_or(Ok(()), |free| {
            Err(self.refused(format_args!("needs at least {} to change its schema, where {} are free", ByteSize(needed_bytes).display().iec(), ByteSize(free).display().iec())))
        })?;
        Ok(Approved { proposal: Proposal { needed_bytes, ..approved.proposal }, ..approved })
    }

    fn approved(&self, proposal: Proposal, state: &State, declared: Option<Catalog>) -> Approved<'spec> {
        Approved { proposal, declaration: self.declaration, login: self.login, environment: self.environment.clone(), records: state.records.clone(), declared }
    }

    fn measured(&self, proposal: Proposal, Observation { state, installation, live: Live { relations, .. }, .. }: &Observation) -> Result<Proposal, PostgresError> {
        let observed = |table: &str| {
            let view = state.catalog.get(&Id { kind: Kind::View, path: table.to_owned() });
            let returning = view.and_then(|view| if let Detail::View(View { base: Some(base), .. }) = &view.detail { Some(base.path.as_str()) } else { None });
            chain!([table], self.declaration.renames.formers(table), returning).find_map(|path| relations.get(path))
        };
        let filled = proposal.steps.iter().filter_map(|step| if let Mode::Backfill { relation, columns } = &step.mode { Some((relation, columns, observed(relation)?)) } else { None });
        let filled = filled.collect_vec();
        let counts = |relation: &Relation| matches!(self.declaration.partitions.get(&relation.table), Some(Partitioning::Count { .. }));
        let is_read = |relation: &Relation| counts(relation) || filled.iter().any(|(.., filled)| filled.table == relation.table);
        PostgresError::unless(
            format_args!("database `{}`", self.database.name),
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
        Ok(Proposal { live: state.catalog.digest(), installation: installation.clone(), steps, fired_triggers, ..proposal })
    }

    fn unevaluated(&self, failure: PostgresError, replica: &Replica, available: &BTreeSet<String>) -> PostgresError {
        let absent = |name: &str| format!("extension {name} is missing on the server");
        let missing = replica.extensions.iter().filter(|extension| !extension.is_creatable(available));
        let missing = missing.map(|extension| extension.needed().map_or_else(|| absent(&extension.name), |needed| needed.to_string()));
        let requested = self.extensions.iter().filter(|extension| !available.contains(&extension.name)).map(|extension| absent(&extension.name));
        match missing.chain(requested).unique().join("\n").as_str() {
            "" => failure,
            missing => self.refused(format_args!("cannot be compared with its schema on the temporary server: {}\n{missing}", Report::new(failure))),
        }
    }

    fn unchanged<'table>(&self, state: &State, tables: impl IntoIterator<Item = &'table Table>, compatibility: BTreeMap<String, Compatibility>) -> Proposal {
        let (live, tables) = (state.catalog.digest(), tables.into_iter().collect_vec());
        Proposal {
            database: self.database.name.to_owned(),
            version: version(self.declaration.files),
            is_new: self.is_new,
            live: live.clone(),
            target: live,
            stages: vec![state.stage(&state.records.excluded)],
            compatibility,
            partitions: tables.iter().flat_map(|table| &table.missing).map(|partition| (partition.name.to_string(), partition.statement.clone())).collect(),
            limitations: tables.iter().filter_map(|table| Some(Limitation::Partitions { table: table.name.clone(), refusal: table.excess.clone()? })).collect(),
            ..
        }
    }

    async fn evaluate(&self, administrator: Session<'_>, cluster: &Capabilities, observation: &Observation) -> Result<(Proposal, Catalog), PostgresError> {
        let copy = self.copy(administrator, observation, cluster, |role| cluster.roles.contains_key(role)).await?;
        copy.extend(cluster).await?;
        let (declared, tables) = (copy.declare().await?, copy.tables().await?);
        let proposal = match self.declaration.reviewed {
            Some(Review::Changes(reviewed)) => Proposal::clone(reviewed),
            Some(Review::Files | Review::Unchanged) | None => {
                administrator.psql(format!("DROP DATABASE {} WITH (FORCE)", identifier(self.database.name)).as_bytes(), &[]).await?;
                self.rehearse(administrator, cluster, observation, &declared, &tables).await?
            }
        };
        Ok((proposal, declared))
    }

    async fn rehearse(&self, administrator: Session<'_>, cluster: &Capabilities, observation: &Observation, declared: &Catalog, tables: &[Table]) -> Result<Proposal, PostgresError> {
        let Observation { state: observed, live, .. } = observation;
        let Declaration { renames, needed_versions, reviewed, .. } = self.declaration;
        let copy = self.copy(administrator, observation, cluster, |_| true).await?;
        let catalog = if matches!(reviewed, Some(Review::Files)) && !self.is_new { copy.catalog().await? } else { observed.catalog.clone() };
        let held = State { catalog, records: observed.records.clone() };
        copy.restore(&held, &live.relations).await?;
        copy.extend(cluster).await?;
        let start = if self.is_pending() { copy.completed(&copy.state().await?) } else { held.clone() };
        let due = start.due(declared, renames, needed_versions)?;
        let before = copy.run(&due.before, |state| state).await?;
        copy.judge(&due.judgements).await?;
        let prepared = before.last().map_or_else(|| start.clone(), |(_, reached)| copy.completed(reached));

        let is_adopted = |id: &Id| declared.get(id).is_none() && prepared.catalog.get(id).is_some_and(|object| object.origin != Origin::Managed);
        let adopts = matches!(self.database.acquisition, Acquisition::Adopt(_) | Acquisition::Contents(_)) && observed.records.versions.is_empty();
        let adopted = prepared.catalog.ids().filter(|id| adopts && is_adopted(id)).cloned().collect::<BTreeSet<_>>();
        let excluded = &observed.records.excluded | &adopted;
        let changes = prepared.changes(declared, needed_versions, &adopted).map_err(|conflict| self.conflicting(conflict))?;
        let following = copy.run(changes.steps.iter().chain(&due.after), |state| state.stage(&excluded)).await?;
        let before = before.into_iter().map(|(step, state)| (step, state.stage(&excluded)));
        let (steps, reached): (Vec<_>, Vec<_>) = before.chain(following).unzip();
        let outcome = copy.catalog().await?;
        let is_kept = |(id, disposition): (&Id, &Disposition)| matches!(disposition, Disposition::Compatibility | Disposition::Deferred { .. }) && outcome.get(id).is_some();
        let tables = tables.iter().chain(&observation.tables).map(|table| (&table.name, table)).collect::<BTreeMap<_, _>>();
        let planned = self.unchanged(observed, tables.into_values(), changes.compatibility);
        let kept_for = if changes.dispositions.iter().any(is_kept) { needed_versions.clone() } else { BTreeSet::new() };
        Ok(Proposal {
            target: changes.target,
            steps,
            stages: chain!([&held, &start].map(|state| state.stage(&excluded)), reached).collect(),
            hazards: changes.hazards,
            dispositions: changes.dispositions,
            kept_for,
            adopted,
            limitations: due.limitations.into_iter().chain(planned.limitations).collect(),
            ..planned
        })
    }

    fn permitted(&self, foreign: &BTreeMap<Id, Holder>, is_refused: impl Fn(&Id, &Holder) -> bool) -> Result<(), PostgresError> {
        let is_own = |holder: &Holder| self.is_new && holder.owner == "pg_database_owner";
        let refused = foreign.iter().filter(|(id, holder)| !is_own(holder) && is_refused(id, holder));
        let refused = refused.map(|(id, holder)| format!("cannot change {id} of database `{}`, which belongs to `{}`", self.database.name, holder.owner));
        PostgresError::unless(format_args!("login `{}`", self.login.user), refused)
    }

    async fn copy<'session>(
        &'session self,
        administrator: Session<'session>,
        Observation { state: live, replica, .. }: &'session Observation,
        cluster: &Capabilities,
        exists: impl Fn(&String) -> bool,
    ) -> Result<SchemaCopy<'session>, PostgresError> {
        let (DatabaseSpec { name, roles, .. }, owner) = (self.database, identifier(self.login.user));
        let session = replica.create(administrator, name, exists).await?;
        let configured = self.settings.map(|Settings { declared, undeclared }| {
            let resets = undeclared == UndeclaredSettings::Reset;
            let query = format!("SELECT coalesce(changes, '') AS changes FROM ({}) settled(unusable, changes) \\bind :settings {resets} \\gset\nBEGIN;\n:changes;\nCOMMIT;\n", settings::CHANGES);
            (query, format!("settings={}", serde_json::json!(declared)))
        });
        let (configuration, declared) = configured.unzip();
        let names = roles.iter().unique().map(literal).join(", ");
        let owned = format!(
            "SELECT format('CREATE ROLE %I', name) FROM unnest(ARRAY[{names}]) name WHERE NOT EXISTS (SELECT FROM pg_catalog.pg_roles WHERE rolname = name) \\gexec
ALTER ROLE {owner} LOGIN CONNECTION LIMIT -1;
ALTER DATABASE {} OWNER TO {owner};",
            identifier(name)
        );
        let prepared = replica.preparation(|extension| extension.is_creatable(&cluster.extensions));
        let variables = declared.iter().flat_map(|declared| ["-v", declared]).collect_vec();
        session.psql(format!("{prepared};\n{}{owned}", configuration.unwrap_or_default()).as_bytes(), &variables).await?;
        Ok(SchemaCopy { session, comparison: self, live })
    }
}

struct SchemaCopy<'run> {
    session: Session<'run>,
    comparison: &'run Comparison<'run>,
    live: &'run State,
}

impl SchemaCopy<'_> {
    const fn owner(&self) -> Session<'_> { Session { user: self.comparison.login.user, settings: &[SESSION_SETTINGS, LOGIN_SETTINGS, RUN_SETTINGS], ..self.session } }

    async fn catalog(&self) -> Result<Catalog, PostgresError> { self.session.read(self.comparison.environment.reading(Catalog::QUERY).as_bytes()).await }

    async fn state(&self) -> Result<State, PostgresError> {
        let query = format!("SELECT json_build_object('catalog', ({}), 'records', ({}))", Catalog::QUERY, Records::QUERY);
        self.session.read(self.comparison.environment.reading(&query).as_bytes()).await
    }

    fn completed(&self, State { catalog, records: Records { renames, .. } }: &State) -> State {
        let external = self.live.catalog.objects.iter().filter(|(id, _)| id.kind == Kind::External);
        let objects = catalog.objects.iter().chain(external).map(|(id, object)| (id.clone(), object.clone())).collect();
        State { catalog: Catalog { objects, ..Catalog::default() }, records: Records { renames: renames.clone(), ..self.live.records.clone() } }
    }

    async fn difference(&self, catalog: &Catalog) -> Result<Changes, PostgresError> {
        self.catalog().await?.changes(catalog, &Retention { .. }).map_err(|conflict| self.comparison.conflicting(conflict))
    }

    async fn extend(&self, cluster: &Capabilities) -> Result<(), PostgresError> {
        let changes = self.comparison.extensions.iter().filter(|extension| cluster.extensions.contains(&extension.name));
        self.session.psql(changes.map(ExtensionChange::statement).join(";\n").as_bytes(), &[]).await.map(drop)
    }

    // --- [DECLARATION]

    async fn declare(&self) -> Result<Catalog, PostgresError> {
        let Self { session, comparison, .. } = self;
        let files = sql(comparison.declaration.files).map(|(path, bytes)| (path.display().to_string(), bytes)).collect_vec();
        let uploads = files.iter().map(|(name, bytes)| upload(&format!("{WORKING_DIRECTORY}/{name}"), bytes.as_slice())).collect_vec();
        session.psql(DECLARATION_EFFECTS.as_bytes(), &[]).await?;
        session.commands.client.upload(session.commands.container, &uploads).await?;
        let (limits, restricted) = (limits(), format!("\\restrict {}", random_password().expose_secret()));
        let opened = files.iter().map(|(name, _)| format!("SELECT pg_catalog.set_config('declaration.file', {}, false)", literal(name))).collect_vec();
        let run = iter::zip(&opened, &files).flat_map(|(opened, (name, _))| ["-c", opened, "-f", name, "-c", "COMMIT", "-c", "SELECT \"folder effects\".end_file()"]);
        let owner = Session { user: comparison.login.user, settings: &[&limits], ..*session };
        owner.psql(b"", &["-c", &restricted].into_iter().chain(run).collect_vec()).await?;
        let noted =
            session.read::<Vec<ForbiddenStatement>>(b"SELECT coalesce(jsonb_agg(effects ORDER BY place), '[]') FROM \"folder effects\".effects; DROP SCHEMA \"folder effects\" CASCADE;").await?;
        let subject = Subject::Database(comparison.database.name.to_owned());
        let refused = noted.into_iter().map(|ForbiddenStatement { path, statement, effect }| Refusal::SchemaStatement { path, statement, effect });
        PostgresError::all(refused.map(|reason| PostgresError::Refusal { subject: subject.clone(), reason }))?;
        self.catalog().await
    }

    async fn tables(&self) -> Result<Vec<Table>, PostgresError> {
        let declared = stream::iter(self.comparison.declaration.partitions).then(async |(name, partitioning)| {
            let request = format!("table={}", Table::request(name, partitioning));
            let query = format!("BEGIN;\n{};\n{} \\bind :table \\g\nCOMMIT;\n", Table::ZONE, Table::QUERY);
            let answer = self.session.read_lines::<Result<Table, partitions::Refusal>>(query.as_bytes(), &["-v", &request]).await?;
            answer.into_iter().next().unwrap_or(Err(partitions::Refusal::Absent)).map_err(|refusal| self.comparison.refused(format_args!("declares partitions of `{name}`, which {refusal}")))
        });
        let (tables, refused): (Vec<_>, Vec<_>) = declared.collect::<Vec<_>>().await.into_iter().partition_result();
        PostgresError::all(refused).map(|()| tables)
    }

    // --- [REHEARSAL]

    async fn restore(&self, State { catalog, records }: &State, relations: &BTreeMap<String, Relation>) -> Result<(), PostgresError> {
        const REHEARSAL: &str = include_str!("schema/rehearsal.sql");
        let copied = Catalog { objects: catalog.objects.clone(), ..Catalog::default() };
        let created = self.difference(&copied).await?;
        let is_copied = |table: &str| catalog.get(&Id { kind: Kind::Table, path: table.to_owned() }).is_some_and(|held| held.origin != Origin::Managed);
        let hidden = relations.iter().filter(|(table, relation)| !relation.bounds.is_empty() && is_copied(table)).map(|(table, relation)| (table, &relation.bounds)).collect::<BTreeMap<_, _>>();
        let hidden = literal(&serde_json::json!(hidden).to_string());
        let granted = copied.objects.values().flat_map(|object| object.privileges.iter().chain(object.view_columns().iter().filter_map(|column| column.privileges.as_ref())));
        let positions = copied.objects.values().filter_map(|object| if let Detail::Sequence(sequence) = &object.detail { sequence.position.zip(object.name.as_ref()) } else { None });
        let positions = positions.map(|(position, name)| format!("SELECT pg_catalog.setval({}, {position})", literal(name)));
        let renamed = records.renames.iter().map(|(table, renamed)| renamed.statement(table));
        let restoring = chain!([SCHEMA.creation()], created.statements().chain(granted).cloned(), positions, renamed).join(";\n");
        self.owner().psql(format!("{restoring};\n{REHEARSAL}\nCALL \"{REHEARSAL_SCHEMA}\".add_partitions({hidden});").as_bytes(), &[]).await?;
        let (copy, unusable) = (self.catalog().await?, catalog.unusable_indexes().map(|id| literal(&id.path)).join(", "));
        let unusable = format!("UPDATE pg_catalog.pg_index SET indisvalid = false WHERE indexrelid = ANY(ARRAY[{unusable}]::regclass[])");
        let inherited = renames(&copy.objects, &copied.objects, |object| matches!(object.origin, Origin::Inherited(_)));
        self.session.psql(inherited.into_values().map(|(_, statement)| statement).chain([unusable]).join(";\n").as_bytes(), &[]).await?;
        let left = self.difference(&copied).await?;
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
            let effects = printed.into_iter().flatten().filter(|_| !self.comparison.is_new).collect_vec();
            let is_awaited = effects.iter().any(|effect| effect.blocks != Blocks::Nothing);
            let mode = if matches!(step.mode, Mode::Transaction(_)) && !is_awaited { Mode::Transaction(None) } else { step.mode.clone() };
            rehearsed.push((Step { mode, statements: step.statements.clone(), effects }, reached(self.state().await?)));
        }
        Ok(rehearsed)
    }

    async fn judge(&self, judgements: &BTreeMap<Id, Vec<String>>) -> Result<(), PostgresError> {
        let session = Session { settings: &[SESSION_SETTINGS, LOGIN_SETTINGS, RUN_SETTINGS, &[("search_path", "")]], ..self.owner() };
        for (column, statements) in judgements {
            let judged = session.psql(format!("BEGIN;\n{};\nROLLBACK;", statements.join(";\n")).as_bytes(), &[]).await;
            judged.map_err(|failure| self.comparison.refused(format_args!("cannot keep {column} equal to its former name: {}", Report::new(failure))))?;
        }
        Ok(())
    }
}

// --- [OPERATIONS] ----------------------------------------------------------------------

async fn compare<'spec>(changed: &[(Comparison<'spec>, Observation)], free_bytes: Option<u64>) -> Vec<(&'spec str, Result<Option<Approved<'spec>>, PostgresError>)> {
    let Some((Comparison { declaration: Declaration { evaluation, .. }, .. }, Observation { settings, .. })) = changed.first() else { return Vec::new() };
    let comparing = async {
        let image = evaluation.docker.acquire(evaluation.image, None).await?.id.to_string();
        let proposing = async |administrator: Session<'_>| {
            let approved = stream::iter(changed).then(async |(comparison, observation)| (comparison.database.name, comparison.propose(administrator, observation, free_bytes).await.map(Some)));
            Ok(approved.collect::<Vec<_>>().await)
        };
        Box::pin(with_server(evaluation.docker, &image, Storage::Memory, settings, proposing)).await
    };
    comparing.await.unwrap_or_else(|failure| changed.iter().map(|(comparison, _)| (comparison.database.name, Err(comparison.refused(Report::new(&failure))))).collect())
}

fn peak_bytes<'step>(steps: impl Iterator<Item = &'step Step>) -> u64 {
    let written = |step: &Step, work| step.effects.iter().filter(|effect| effect.work == work).filter_map(|effect| effect.bytes).sum::<u64>();
    let (_, peak) = steps.fold((0, 0), |(kept, peak), step| {
        let kept = kept + written(step, Work::Backfill);
        (kept, peak.max(kept + written(step, Work::Rewrite)))
    });
    peak
}

impl Server<'_> {
    pub(crate) async fn compare_schemas<'spec>(&self, spec: &ServerSpec<'spec>, plan: &ServerPlan<'spec, Declaration<'spec>>) -> BTreeMap<&'spec str, Result<Option<Approved<'spec>>, PostgresError>> {
        let comparisons = spec.databases.iter().filter_map(|database| Comparison::new(*database, spec, plan, self)).collect_vec();
        let observing = stream::iter(comparisons).map(async |comparison| {
            let source = if comparison.is_new { "template1" } else { comparison.database.name };
            let observation = self.with_cluster(source, async |connection| comparison.observe(connection).await).await;
            (comparison, observation)
        });
        let observed = observing.buffered(self.concurrency.get()).collect::<Vec<_>>().await;
        let (changed, settled): (Vec<_>, Vec<_>) = observed.into_iter().partition_map(|(comparison, observation)| match observation {
            Ok(Either::Right(observation)) => Either::Left((comparison, observation)),
            Ok(Either::Left(settled)) => Either::Right((comparison.database.name, Ok(settled))),
            Err(failure) => Either::Right((comparison.database.name, Err(failure))),
        });
        let images = changed.into_iter().into_group_map_by(|(comparison, _)| comparison.declaration.evaluation.image.to_string()).into_values();
        let comparing = stream::iter(images).then(async |changed| compare(&changed, plan.observed.capacity.free_bytes).await);
        settled.into_iter().chain(comparing.collect::<Vec<_>>().await.into_iter().flatten()).collect()
    }
}

impl Environment {
    pub(crate) async fn observe(&self, connection: &mut PgConnection) -> Result<(State, String), PostgresError> { self.read(connection, false).await.map(|(state, .., basis)| (state, basis)) }

    async fn read(&self, connection: &mut PgConnection, is_template: bool) -> Result<(State, Replica, BTreeMap<String, String>, String), PostgresError> {
        const CAPACITY: &str = "SELECT jsonb_object_agg(name, setting) FROM pg_catalog.pg_settings WHERE name IN ('max_connections', 'max_locks_per_transaction', 'max_prepared_transactions')";
        let settings = match self.hosting {
            Hosting::SelfHosted => configuration::current(&mut *connection).await?.configured,
            Hosting::Managed => sqlx::query_scalar::<_, Json<_>>(CAPACITY).fetch_one(&mut *connection).await?.0,
        };
        let state = State::read(&mut *connection, &self.scope).await?;
        let replica = Replica::read(connection, manifest::Scope { is_template, .. }).await?;
        let extensions = replica.extensions.iter().map(|extension| &extension.create).collect_vec();
        let basis = digest([serde_json::json!([self.inputs, settings, replica.create, replica.prepare, extensions]).to_string(), state.digest()]);
        Ok((state, replica, settings, basis))
    }

    fn reading(&self, query: &str) -> String { format!("BEGIN;\n{};\n{query};\nCOMMIT;\n", self.scope.settings()) }
}
