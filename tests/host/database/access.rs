use core::assert_matches;
use core::error::Error;
use core::num::NonZero;
use core::time::Duration;
use std::collections::{BTreeMap, BTreeSet};
use std::path::Path;

use itertools::Itertools;
use jiff::Timestamp;
use serde::Deserialize;
#[cfg(target_os = "linux")]
use serde_json::json;
use sqlx::postgres::{PgConnectOptions, PgListener};
use sqlx::{AssertSqlSafe, Connection, PgConnection, PgPool, Row};
use tokio::time::timeout;
use tokio_util::sync::CancellationToken;
use zirbana::decoding::read;
use zirbana::hosting::{ResourceKind, ServiceKind};
use zirbana::literal;
use zirbana::reference::{Kind, LOCAL};
use zirbana_deployment::DeploymentError;
use zirbana_deployment::continuity::Database;
#[cfg(target_os = "linux")]
use zirbana_deployment::host::paths::Directory;
use zirbana_deployment::host::paths::{EngineHome, Location};
use zirbana_deployment::host::{Host, Run};
use zirbana_deployment::plan::Target;
use zirbana_deployment::requests::access::{Connect, Exec};
use zirbana_deployment::requests::queues::{DatabaseReport, QueueConflicts, QueuePause, QueueReport, QueueState, QueueStatus, QueueTarget};
use zirbana_deployment::requests::{Command, Operation, Streams, defined, invoke};
use zirbana_deployment::rollout;
use zirbana_deployment::state::ClaimStore;
use zirbana_jobs::postgres::schema::Schema;
use zirbana_jobs::{DeadLetter, NewJob, Outcome, Postgres, WorkerConfig};
use zirbana_jobs_tests::work;
use zirbana_placement::catalog::instance;
use zirbana_postgres::PostgresError;
use zirbana_state::{Files, Scope, StateFailure};
use zirbana_state_tests::holder;
use zirbana_terminal::process::ExitStatus;

use super::server::{login, until};
use crate::support::endpoint::docker_host;
#[cfg(target_os = "linux")]
use crate::support::machine::{Machine, WITHIN, app, internet};
use crate::support::services::{LocalServices, endpoints};
use crate::support::{ENGINE, session, succeeded};

// --- [VALUES] --------------------------------------------------------------------------

const APPS: [(&str, &str); 6] = [
    ("api", "resources: { db: postgres(), outgoing: queue('uploads'), tasks: queue() }"),
    ("billing", "resources: { ledger: postgres(), audit: postgres(), charges: queue('invoices', { database: 'audit' }) }"),
    ("desk", "resources: { archive: postgres(), ledger: postgres(), sales: receive(queue('invoices'), { database: 'ledger' }) }"),
    ("media", "resources: { store: postgres(), inbox: receive(queue('uploads')), returns: receive(queue('refunds')) }"),
    ("notify", "resources: { outgoing: queue('uploads') }, processes: { web: {}, events: {} }"),
    ("shop", "resources: { refunds: queue('refunds') }"),
];

const LOGINS: [(&str, &str, &str); 13] = [
    ("api.db", "api_db", "api_db"),
    ("api.outgoing", "api_db", "api_db"),
    ("api.tasks", "api_db", "api_db"),
    ("billing.audit", "billing_audit", "billing_audit"),
    ("billing.charges", "billing_audit", "billing_audit"),
    ("billing.ledger", "billing_ledger", "billing_ledger"),
    ("desk.archive", "desk_archive", "desk_archive"),
    ("desk.ledger", "desk_ledger", "desk_ledger"),
    ("desk.sales", "desk_ledger", "desk_ledger"),
    ("media.inbox", "media_store", "media_store"),
    ("media.returns", "media_store", "media_store"),
    ("notify.outgoing", "notify_outgoing", "media_store"),
    ("shop.refunds", "shop_refunds", "media_store"),
];

const ROUTES: [Route; 3] = [Route::Connect, Route::Direct, Route::Pooled];

const GRANTS: &str = "SELECT string_agg(proname, ',' ORDER BY proname) FROM pg_proc WHERE pronamespace = 'jobs'::regnamespace AND has_function_privilege(oid, 'EXECUTE')";

const IDENTITY: &str = "SELECT session_user || '/' || current_user || '@' || current_database()";

const JOBS: &str = "SELECT count(*)::text FROM jobs.job";

// --- [FIXTURES] ------------------------------------------------------------------------

#[derive(Debug, Clone, Copy, derive_more::Display)]
enum Route {
    Connect,
    Direct,
    Pooled,
}

#[derive(Deserialize)]
struct Resource {
    url: String,
    pool_url: String,
    read_url: Option<String>,
}

struct Backend {
    services: LocalServices,
    resources: BTreeMap<String, Resource>,
}

impl Backend {
    async fn deployed() -> Result<Self, Box<dyn Error>> {
        let services = LocalServices::new("host-access").await?;
        let root = &services.host.root;
        let packages = root.join("node_modules");
        fs_err::create_dir(&packages)?;
        fs_err::os::unix::fs::symlink(Path::new(env!("CARGO_MANIFEST_DIR")).with_file_name("sdks/typescript/zirbana"), packages.join("zirbana"))?;
        for (app, _) in APPS {
            fs_err::create_dir(root.join(app))?;
            fs_err::write(root.join(app).join("package.json"), format!(r#"{{"name":"{app}","version":"1.0.0","type":"module"}}"#))?;
        }
        let apps = APPS.iter().format_with(", ", |(app, options), out| out(&format_args!("app('{app}', node('./{app}'), {{ {options} }})")));
        let (backend, postgres) = (&services.backend, instance(ServiceKind::Resource(ResourceKind::Postgres)));
        let source = format!(
            "import {{ app, backend, instance, local, node, postgres, queue, receive }} from 'zirbana';
export default backend('{backend}', {apps}, local(instance('postgres', '{postgres}')));"
        );
        fs_err::write(root.join("backend.ts"), source)?;
        let mut deployed = Self { services, resources: BTreeMap::new() };
        let host = deployed.host();
        let run = Run::new("apply", host.started).with_parallel(NonZero::new(2));
        let applied = Box::pin(defined(&run, &host, async |lifetime, definition| Box::pin(rollout::apply(lifetime, definition.document(), (&Target::Local, &BTreeSet::new()), &host)).await)).await?;
        applied.outcome.failures.into_iter().next().map_or(Ok(()), Err)?;
        let _leases = session(&host.home).await?;
        for (app, _) in APPS {
            deployed.resources.extend(deployed.generated(app).await?);
        }
        Ok(deployed)
    }

    fn host(&self) -> Host { Host { started: Timestamp::now(), ..self.services.host.clone() } }

    async fn generated(&self, app: &str) -> Result<BTreeMap<String, Resource>, Box<dyn Error>> {
        let script = format!(
            "import {{ resources }} from './zirbana/resources.ts';
const entries = Object.entries(resources()).map(([key, {{ url, poolUrl, readUrl }}]) => ['{app}.' + key, {{ url, pool_url: poolUrl, read_url: readUrl }}]);
process.stdout.write(JSON.stringify(Object.fromEntries(entries)));"
        );
        let exec = Exec { app: format!("app:{app}").parse()?, command: ["node", "--input-type=module", "-e", &script].map(Into::into).into(), stdin: None };
        let (host, mut stdout, mut stderr) = (self.host(), Vec::new(), Vec::new());
        let ended = Box::pin(exec.execute(&Run::new(Exec::NAME, host.started), &host, Some(Streams { stdout: &mut stdout, stderr: &mut stderr }))).await?;
        match ended {
            Ok(ExitStatus::Exited(0)) => Ok(read(&stdout)?),
            _ => Err(format!("{app} printed no connections: {ended:?}\n{}", String::from_utf8_lossy(&stderr)).into()),
        }
    }

    fn resource(&self, request: &str) -> Result<&Resource, String> { self.resources.get(request).ok_or_else(|| format!("no app holds {request}")) }

    async fn replay_by_order(&self) -> Result<(), Box<dyn Error>> {
        let host = self.host();
        let queue = async |args: &[&str]| -> Result<String, Box<dyn Error>> {
            let mut engine = tokio::process::Command::new(ENGINE);
            engine.arg("queue").args(args).arg("--json").current_dir(&host.root).env("HOME", &host.home).env("DOCKER_HOST", docker_host()?);
            succeeded(engine.kill_on_drop(true).output().await?)
        };
        let outgoing = self.resource("notify.outgoing")?;
        let mut pooled = PgConnection::connect(&outgoing.pool_url).await?;
        let receiver = PgPool::connect(&self.resource("media.inbox")?.url).await?;
        let worker = Postgres::new(receiver, Schema::default()).queue("uploads".to_owned(), WorkerConfig::default());
        let order = "order-7";
        let schema = Schema::default();
        let job = NewJob::new(&7)?.with_key(order.to_owned());
        let mut transaction = pooled.begin().await?;
        let mut web = PgConnection::connect(&outgoing.url).await?;
        let mut events = PgConnection::connect(&outgoing.url).await?;
        let id = schema.send(&mut web, "uploads", &job).await?;
        let repeated = [schema.send(&mut events, "uploads", &job).await?, schema.send(&mut *transaction, "uploads", &job).await?];
        assert_eq!(repeated, [id, id], "both direct senders and the pool share the receiver's key reservation");
        transaction.commit().await?;
        pooled.close().await?;
        events.close().await?;
        web.close().await?;
        worker.complete(work(&worker).await?.lease.completion(Outcome::Failed { reason: None })).await?;
        let found = queue(&["dead", "app:api/queue:outgoing", "--key", order]).await?;
        let mut response = serde_json::Deserializer::from_str(&found);
        let report: QueueReport<Vec<DeadLetter>> = serde_path_to_error::deserialize(&mut response)?;
        response.end()?;
        let [DatabaseReport { database, result }] = report.databases.as_array().ok_or_else(|| format!("expected one receiver, got {report:?}"))?;
        let [letter] = result.as_array().ok_or_else(|| format!("expected one dead letter, got {result:?}"))?;
        assert_eq!((database.name.as_str(), letter.id, letter.key.as_deref()), ("media_store", id, Some(order)), "the receiver's database holds the dead letter");
        let address = "queue:uploads".parse()?;
        let target = QueueTarget { address, environment: Target::Local, database: Some(database.clone()) };
        let request = QueueConflicts { target, after: None, limit: None };
        let conflicts = invoke(request, &Run::new(QueueConflicts::NAME, host.started), &host).await;
        assert_matches!(conflicts, Err((error, None)) if matches!(*error, DeploymentError::Resource { .. }), "the receiver cannot answer for the sender's outbox");
        queue(&["replay", "queue:uploads", "--job", &letter.id.to_string(), "--finished", &letter.finished.to_string()]).await?;
        let replayed = work(&worker).await?;
        assert_eq!((replayed.lease.id, replayed.decode::<i32>()?), (id, 7), "replay keeps the dead letter's job and payload");
        Ok(worker.complete(replayed.lease.completion(Outcome::Completed)).await?)
    }

    async fn interrupted_status(&self) -> Result<(), Box<dyn Error>> {
        let held = self.services.stored(ServiceKind::Resource(ResourceKind::Postgres)).await?;
        let address = endpoints(&held)?;
        let mut receiver = login(address.server, "postgres", address.password, "media_store").await?;
        let mut locked = receiver.begin().await?;
        let blocker: i32 = sqlx::query_scalar("SELECT pg_backend_pid() FROM jobs.queue WHERE name = 'uploads' FOR UPDATE").fetch_one(&mut *locked).await?;
        let pool = PgPool::connect(&self.resource("api.db")?.url).await?;
        let host = self.host();
        let stop = CancellationToken::new();
        let run = Run::new(QueueStatus::NAME, host.started).with_parallel(Some(NonZero::<usize>::MIN)).with_cancellation(stop.clone());
        let target = QueueTarget { address: "queue:uploads".parse()?, environment: Target::Local, database: None };
        let mut reading = core::pin::pin!(invoke(QueueStatus { target, job: None }, &run, &host));
        tokio::select! {
            early = &mut reading => return Err(format!("status finished while the receiver was locked: {early:?}").into()),
            waiting = until(&pool, format!("EXISTS (SELECT FROM pg_stat_activity WHERE {blocker} = ANY(pg_blocking_pids(pid)))")) => waiting?,
        }
        stop.cancel();
        let answer = reading.await;
        locked.rollback().await?;
        let report = match answer {
            Err((error, Some(report))) if error.is_cancelled() => report,
            other => return Err(format!("expected the sender's status before cancellation, got {other:?}").into()),
        };
        let status: QueueReport<QueueState> = serde_path_to_error::deserialize(report)?;
        let sender = Database { instance: instance(ServiceKind::Resource(ResourceKind::Postgres)), name: "api_db".to_owned() };
        assert_matches!(status.databases.as_slice(), [DatabaseReport { database, result: QueueState::Statistics(_) }] if *database == sender);
        Ok(())
    }

    async fn replaced_cluster(&self) -> Result<(), Box<dyn Error>> {
        let host = self.host();
        let files = Files::new(EngineHome::User(&host.home).path(Location::Checkout { project: &self.services.project.name }));
        let store = ClaimStore::new(files, &self.services.backend, None);
        let claim = store.open(&literal!(Name, LOCAL), Scope::everything(), &holder("replacement")).await?;
        let instance = instance(ServiceKind::Resource(ResourceKind::Postgres));
        let replaced = claim
            .update(|state| {
                let held = state.services.instances.get_mut(&instance);
                Ok::<_, StateFailure>(held.and_then(|held| {
                    let current = held.system_identifier?;
                    held.system_identifier = Some(!current);
                    Some(current)
                }))
            })
            .await;
        claim.release().await?;
        let current = replaced?.ok_or("the deployment did not record its PostgreSQL cluster")?;
        let database = Database { instance, name: "media_store".to_owned() };
        let target = QueueTarget { address: "queue:uploads".parse()?, environment: Target::Local, database: Some(database) };
        let pause = invoke(QueuePause { target, resume: false }, &Run::new(QueuePause::NAME, host.started), &host).await;
        let mut receiver = PgConnection::connect(&self.resource("media.inbox")?.url).await?;
        let status = Schema::default().statistics_for(&mut receiver, "uploads").await?;
        assert_matches!(status.queues.as_slice(), [queue] if !queue.paused);
        assert_matches!(pause, Err((deref!(DeploymentError::During { source: deref!(DeploymentError::Postgres(PostgresError::ClusterMismatch { expected, found })), .. }), None))
            if (expected, found) == (!current, current));
        Ok(())
    }

    async fn run(&self, route: Route, request: &str, statements: &[String]) -> Result<Vec<Result<String, String>>, Box<dyn Error>> {
        let resource = self.resource(request)?;
        match route {
            Route::Connect => self.connect(request, if resource.read_url.is_some() { Kind::Database } else { Kind::Queue }, statements).await,
            Route::Direct => answers(&resource.url, statements).await,
            Route::Pooled => answers(&resource.pool_url, statements).await,
        }
    }

    async fn connect(&self, request: &str, kind: Kind, statements: &[String]) -> Result<Vec<Result<String, String>>, Box<dyn Error>> {
        let input = statements.iter().format_with("", |statement, out| out(&format_args!("{statement};\n\\echo = :SQLSTATE\n")));
        let (app, key) = request.split_once('.').ok_or("a request names its app and key")?;
        let connect = Connect {
            name: format!("app:{app}/{kind}:{key}").parse()?,
            environment: Target::Local,
            command: Vec::new(),
            stdin: Some(format!("\\set QUIET on\n\\pset format unaligned\n\\pset tuples_only on\n{input}")),
        };
        let (host, mut stdout, mut stderr) = (self.host(), Vec::new(), Vec::new());
        let ended = Box::pin(connect.execute(&Run::new(Connect::NAME, host.started), &host, Some(Streams { stdout: &mut stdout, stderr: &mut stderr }))).await?;
        let printed = String::from_utf8(stdout)?;
        let answered = printed.lines().collect::<Vec<_>>();
        let answered = answered.split_inclusive(|line| line.starts_with("= ")).filter_map(|lines| lines.split_last()).map(|(state, rows)| match state.trim_start_matches("= ") {
            "00000" => Ok(rows.join("\n")),
            refused => Err(refused.to_owned()),
        });
        match ended {
            Ok(ExitStatus::Exited(0)) => Ok(answered.collect()),
            _ => Err(format!("{request} ended {ended:?}\n{printed}\n{}", String::from_utf8_lossy(&stderr)).into()),
        }
    }
}

async fn answers(url: &str, statements: &[String]) -> Result<Vec<Result<String, String>>, Box<dyn Error>> {
    let mut client = PgConnection::connect(url).await?;
    let mut answered = Vec::with_capacity(statements.len());
    for statement in statements {
        answered.push(match sqlx::raw_sql(AssertSqlSafe(statement.as_str())).fetch_all(&mut client).await {
            Ok(rows) => Ok(rows.iter().map(|row| row.try_get::<String, _>(0)).collect::<Result<Vec<_>, _>>()?.join("\n")),
            Err(sqlx::Error::Database(refusal)) => Err(refusal.code().ok_or("PostgreSQL refused without a SQLSTATE")?.into_owned()),
            Err(other) => return Err(other.into()),
        });
    }
    client.close().await?;
    Ok(answered)
}

fn refused(state: &str) -> Result<String, String> { Err(state.to_owned()) }

fn sent(queue: &str, from: &str) -> String { format!("SELECT count(*)::text FROM jobs.send('{queue}', json_build_object('from', '{from}'))") }

fn signaled(queue: &str, from: &str) -> String { format!("SELECT count(*)::text FROM jobs.signal('{queue}', '{from}', '{{}}')") }

fn consumed(queue: &str) -> String {
    format!("SELECT payload->>'from' FROM jobs.lease('{queue}', ARRAY(SELECT uuidv7() FROM generate_series(1, 10)), 5, '1 min', NULL) WHERE jobs.complete(id, delivery) ORDER BY payload->>'from'")
}

fn staged(queue: &str, from: &str, end: &str) -> String { format!("BEGIN; INSERT INTO upload SELECT '{from}', jobs.send('{queue}', json_build_object('from', '{from}')); {end}") }

// --- [TESTS] ---------------------------------------------------------------------------

#[cfg(target_os = "linux")]
#[tokio::test]
async fn a_selected_release_preserves_another_schema_and_recovery_retires_its_removed_logins() -> Result<(), Box<dyn Error>> {
    let machine = Machine::start("retained-logins").await?;
    let processes = json!({ "serve": { "entry": ["tail", "-f", "/dev/null"], "keep": { "stop": { "signal": "KILL" } } } });
    let web = app("web", &json!({ "db": { "postgres": {} } }), &processes);
    let desk = app("desk", &json!({ "db": { "postgres": { "structure": { "folder": "./sql" } } } }), &processes);
    let environment = |apps: &[&str]| json!({ "instances": [{ "id": "instance:rows", "service": "postgres", "serves": apps }] });
    let sql = machine.author.path().join("sql");
    fs_err::create_dir(&sql)?;
    fs_err::write(sql.join("items.sql"), "CREATE TABLE items(id uuid PRIMARY KEY);")?;
    machine.define(&json!([web, desk]), &environment(&["app:web", "app:desk"]))?;
    machine.converge().await?;

    let mut database = machine.postgres("desk_db").await?;
    let id = sqlx::query_scalar::<_, uuid::Uuid>("INSERT INTO items VALUES (uuidv7()) RETURNING id").fetch_one(&mut database).await?;
    database.close().await?;
    fs_err::write(sql.join("items.sql"), "CREATE TABLE items(id uuid PRIMARY KEY, cost integer NOT NULL);")?;
    succeeded(timeout(WITHIN, machine.engine(&["apply", "production", "app:web"]).envs(internet()).output()).await??)?;
    let state = machine.state().await?;
    let stored = state.services.instances.get("rows").ok_or("missing shared database server")?;
    let (user, password) = stored.login("desk_db").ok_or("missing writer")?;
    let mut writer = login(endpoints(stored)?.server, user, password, "desk_db").await?;
    assert_eq!(sqlx::query_scalar::<_, uuid::Uuid>("SELECT id FROM items").fetch_one(&mut writer).await?, id);
    writer.close().await?;

    machine.define(&json!([web]), &environment(&["app:web"]))?;
    fs_err::remove_dir_all(EngineHome::User(&machine.path("home")).path(Location::Directory(Directory::Store)))?;
    machine.converge().await?;
    let enabled = sqlx::query_scalar::<_, bool>("SELECT rolcanlogin FROM pg_roles WHERE rolname IN ('desk_db', 'desk_db_read', 'desk_db_owner')");
    assert_eq!(enabled.fetch_all(&mut machine.postgres("postgres").await?).await?, [false; 3]);
    Ok(())
}

#[tokio::test]
async fn each_connection_of_an_app_serves_its_own_requests_and_nothing_else() -> Result<(), Box<dyn Error>> {
    let done = |answer: &str| Ok::<_, String>(answer.to_owned());
    let backend = Backend::deployed().await?;
    backend.interrupted_status().await?;
    backend.replay_by_order().await?;
    let databases = LOGINS.iter().map(|&(_, _, database)| database).collect::<BTreeSet<_>>();

    let held = backend.services.stored(ServiceKind::Resource(ResourceKind::Postgres)).await?;
    let address = endpoints(&held)?;
    let mut administrator = login(address.server, "postgres", address.password, "postgres").await?;

    let urls = backend.resources.values().flat_map(|resource| [Some(&resource.url), resource.read_url.as_ref()]).flatten();
    let logins = urls.map(|url| url.parse::<PgConnectOptions>().map(|options| options.get_username().to_owned())).collect::<Result<Vec<_>, _>>()?;
    let admits = "SELECT rolname::text, datname::text FROM pg_roles, pg_database WHERE rolname = ANY($1) AND datname = ANY($2) AND has_database_privilege(rolname, datname, 'CONNECT')";
    let admitted = sqlx::query_as::<_, (String, String)>(admits).bind(logins).bind(Vec::from_iter(databases.iter().copied())).fetch_all(&mut administrator).await?;
    let readers = databases.iter().map(|&database| (format!("{database}_read"), database.to_owned()));
    let own = LOGINS.iter().map(|&(_, role, database)| (role.to_owned(), database.to_owned())).chain(readers).collect::<BTreeSet<_>>();
    assert_eq!(admitted.into_iter().collect::<BTreeSet<_>>(), own, "databases that let each login in");

    for database in ["api.db", "billing.audit"] {
        assert_eq!(backend.run(Route::Direct, database, &["CREATE TABLE upload (origin text, receipt uuid)".to_owned()]).await?, [done("")], "a table of {database}");
    }
    for route in ROUTES {
        for (request, role, database) in LOGINS {
            assert_eq!(backend.run(route, request, &[IDENTITY.to_owned()]).await?, [done(&format!("{role}/{role}@{database}"))], "{request} over {route}");
        }
        for (sender, queue, neighbor, receiver) in [("notify.outgoing", "uploads", "refunds", "media.inbox"), ("shop.refunds", "refunds", "uploads", "media.returns")] {
            let from = format!("{sender} over {route}");
            let statements = [GRANTS.to_owned(), sent(queue, &from), signaled(queue, &from), sent(neighbor, &from), signaled(neighbor, &from), sent("invoices", &from), JOBS.to_owned()];
            let expected = [done("send,send_batch,signal"), done("1"), done("1"), refused("42501"), refused("42501"), refused("JB002"), refused("42501")];
            assert_eq!(backend.run(route, sender, &statements).await?, expected, "{from}, which owns no database");
            assert_eq!(backend.run(route, receiver, &[consumed(queue)]).await?, [done(&from)], "{receiver} over {route}");
        }
        for (sender, queue) in [("api.outgoing", "uploads"), ("billing.charges", "invoices")] {
            let from = format!("{sender} over {route}");
            let written = backend.run(route, sender, &[staged(queue, &from, "COMMIT"), staged(queue, "undone", "ROLLBACK")]).await?;
            assert_eq!(written, [done(""), done("")], "{from}, beside the rows of its app");
        }
        assert_eq!(backend.run(route, "api.tasks", &[sent("api_tasks", "itself"), consumed("api_tasks")]).await?, [done("1"), done("itself")], "a private queue over {route}");
    }

    for (database, sender, queue) in [("api_db", "api.outgoing", "uploads"), ("billing_audit", "billing.charges", "invoices")] {
        let joined = "SELECT origin, queue, message->>'from' FROM upload FULL JOIN jobs.outbox ON receipt = id";
        administrator = login(address.server, "postgres", address.password, database).await?;
        let kept = sqlx::query_as::<_, (Option<String>, Option<String>, Option<String>)>(joined).fetch_all(&mut administrator).await?;
        let from = |route| Some(format!("{sender} over {route}"));
        assert_eq!(kept.into_iter().collect::<BTreeSet<_>>(), ROUTES.map(|route| (from(route), Some(queue.to_owned()), from(route))).into(), "rows and messages {database} committed");
    }

    let db = backend.resource("api.db")?;
    let read = ["SELECT count(*)::text FROM upload", "INSERT INTO upload VALUES ('reader')"].map(str::to_owned);
    assert_eq!(answers(db.read_url.as_deref().ok_or("api.db offers no reader")?, &read).await?, [done("3"), refused("25006")], "the reader of api.db");

    let mut listener = PgListener::connect(&db.url).await?;
    listener.listen("ready").await?;
    let mut pooled = PgConnection::connect(&db.pool_url).await?;
    let process = "SELECT pg_backend_pid()";
    let former = sqlx::query_scalar::<_, i32>(process).fetch_one(&mut pooled).await?;
    assert!(address.reconnect_pooler(None, Duration::from_secs(30)).await?, "PgBouncer kept its connections");
    assert_ne!(sqlx::query_scalar::<_, i32>(process).fetch_one(&mut pooled).await?, former, "a pooled client outlives the connection PgBouncer had for it");
    sqlx::raw_sql("NOTIFY ready, 'from the pool'").execute(&mut pooled).await?;
    let notified = timeout(Duration::from_secs(30), listener.recv()).await.map_err(|_elapsed| "the direct session no longer listens")??;
    assert_eq!(notified.payload(), "from the pool");
    backend.replaced_cluster().await
}
