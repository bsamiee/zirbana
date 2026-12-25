use core::error::Error;
use core::num::NonZero;
use core::time::Duration;
use std::collections::{BTreeMap, BTreeSet};
use std::io;
use std::path::Path;

use itertools::Itertools;
use jiff::Timestamp;
use rstest::rstest;
use serde::Deserialize;
use sqlx::postgres::PgPoolOptions;
use sqlx::{AssertSqlSafe, Connection, PgConnection, PgPool, Row};
use tokio::time::timeout;
use zirbana::hosting::{ResourceKind, ServiceKind};
use zirbana::reference::Kind;
use zirbana_deployment::host::{Host, Run};
use zirbana_deployment::plan::Target;
use zirbana_deployment::requests::access::{Connect, Exec};
use zirbana_deployment::requests::{Command, Streams, defined};
use zirbana_deployment::rollout;
use zirbana_placement::catalog::instance;
use zirbana_terminal::process::ExitStatus;

use super::server::options;
use super::worker::relay;
use crate::support::services::{LocalServices, endpoints};
use crate::support::session;

// --- [VALUES] --------------------------------------------------------------------------

const IDENTITY: &str = "SELECT session_user || '/' || current_user || '@' || current_database()";

const JOBS: &str = "SELECT count(*)::text FROM jobs.job";

// --- [TYPES] ---------------------------------------------------------------------------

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
    queue: Option<Queue>,
}

#[derive(Deserialize)]
struct Queue {
    store: String,
    name: String,
    role: String,
}

struct Backend {
    services: LocalServices,
    resources: BTreeMap<String, Resource>,
}

impl Backend {
    async fn new(case: &str, apps: &[(&str, &str)]) -> Result<Self, Box<dyn Error>> {
        let services = LocalServices::new(case).await?;
        let packages = services.host.root.join("node_modules");
        fs_err::create_dir(&packages)?;
        fs_err::os::unix::fs::symlink(Path::new(env!("CARGO_MANIFEST_DIR")).with_file_name("sdks/typescript/zirbana"), packages.join("zirbana"))?;
        for (app, _) in apps {
            let folder = services.host.root.join(app);
            fs_err::create_dir(&folder)?;
            fs_err::write(folder.join("package.json"), format!(r#"{{"name":"{app}","version":"1.0.0","type":"module"}}"#))?;
        }
        Ok(Self { services, resources: BTreeMap::new() })
    }

    fn host(&self) -> Host { Host { started: Timestamp::now(), ..self.services.host.clone() } }

    async fn declare(&self, apps: &[(&str, &str)]) -> Result<(), Box<dyn Error>> {
        let apps = apps.iter().format_with(",\n", |(app, resources), out| out(&format_args!("app('{app}', node('./{app}'), {{ resources: {{ {resources} }} }})")));
        let backend = &self.services.backend;
        let postgres = instance(ServiceKind::Resource(ResourceKind::Postgres));
        let source = format!(
            "import {{ app, backend, instance, local, node, postgres, queue, receive }} from 'zirbana';
export default backend('{backend}', {apps}, local(instance('postgres', '{postgres}')));"
        );
        let host = self.host();
        fs_err::write(host.root.join("backend.ts"), source)?;
        let run = Run::new("apply", host.started).with_parallel(NonZero::new(2));
        let applied = Box::pin(defined(&run, &host, async |lifetime, definition| Box::pin(rollout::apply(lifetime, definition.document(), (&Target::Local, &BTreeSet::new()), &host)).await)).await?;
        applied.outcome.failures.into_iter().next().map_or(Ok(()), |failure| Err(failure.into()))
    }

    async fn project(&mut self, apps: &[(&str, &str)]) -> Result<(), Box<dyn Error>> {
        self.declare(apps).await?;
        let mut leases = session(&self.services.host.home).await?;
        for (app, _) in apps {
            self.resources.extend(self.projected(app).await?);
        }
        timeout(Duration::from_secs(30), leases.wait()).await??.exit_ok().map_err(io::Error::other)?;
        Ok(())
    }

    async fn projected(&self, app: &str) -> Result<BTreeMap<String, Resource>, Box<dyn Error>> {
        let script = format!(
            "import {{ resources }} from './{app}/zirbana/resources.ts';
const entries = Object.entries(resources()).map(([key, {{ url, poolUrl, name, store, role }}]) =>
    ['{app}.' + key, {{ url, pool_url: poolUrl, queue: role && {{ store, name, role }} }}]);
process.stdout.write(JSON.stringify(Object.fromEntries(entries)));"
        );
        let exec = Exec { app: format!("app:{app}").parse()?, command: ["node", "--input-type=module", "-e", &script].map(Into::into).into(), stdin: None };
        let (host, mut stdout, mut stderr) = (self.host(), Vec::new(), Vec::new());
        let ended = Box::pin(exec.capture(&Run::new(Exec::NAME, host.started), &host, Streams { stdout: &mut stdout, stderr: &mut stderr })).await?;
        match ended.status {
            Some(ExitStatus::Exited(0)) => Ok(zirbana::decoding::read(&stdout)?),
            _ => Err(format!("{app} printed no connections: {ended:?}\n{}", String::from_utf8_lossy(&stderr)).into()),
        }
    }

    #[track_caller]
    fn queue(&self, request: &str, name: &str, role: &str) -> Result<&str, Box<dyn Error>> {
        let queue = self.resources.get(request).and_then(|resource| resource.queue.as_ref()).ok_or_else(|| format!("no queue for {request}"))?;
        assert_eq!((queue.store.as_str(), queue.name.as_str(), queue.role.as_str()), ("postgres", name, role), "{request} generated queue");
        Ok(&queue.name)
    }

    async fn run<const N: usize>(&self, route: Route, request: &str, statements: [String; N]) -> Result<[Result<String, String>; N], Box<dyn Error>> {
        let resource = self.resources.get(request).ok_or_else(|| format!("no app holds {request}"))?;
        let url = match route {
            Route::Connect => return self.connect(request, statements).await,
            Route::Direct => &resource.url,
            Route::Pooled => &resource.pool_url,
        };
        let mut client = PgConnection::connect(url).await?;
        let mut outcomes = [const { Ok(String::new()) }; N];
        for (outcome, statement) in outcomes.iter_mut().zip(statements) {
            *outcome = match sqlx::raw_sql(AssertSqlSafe(statement)).fetch_all(&mut client).await {
                Ok(rows) => Ok(rows.iter().map(|row| row.try_get::<String, _>(0)).collect::<Result<Vec<_>, _>>()?.join("\n")),
                Err(sqlx::Error::Database(refusal)) => Err(refusal.code().ok_or("PostgreSQL refused without a SQLSTATE")?.into_owned()),
                Err(other) => return Err(other.into()),
            };
        }
        client.close().await?;
        Ok(outcomes)
    }

    async fn connect<const N: usize>(&self, request: &str, statements: [String; N]) -> Result<[Result<String, String>; N], Box<dyn Error>> {
        let input = statements.iter().format_with("", |statement, out| out(&format_args!("{statement};\n\\echo = :SQLSTATE\n")));
        let (app, key) = request.split_once('.').ok_or("a request names its app and key")?;
        let kind = if self.resources.get(request).is_none_or(|resource| resource.queue.is_some()) { Kind::Queue } else { Kind::Database };
        let connect = Connect {
            name: format!("app:{app}/{kind}:{key}").parse()?,
            environment: Target::Local,
            command: Vec::new(),
            stdin: Some(format!("\\set QUIET on\n\\pset format unaligned\n\\pset tuples_only on\n{input}")),
        };
        let (host, mut stdout, mut stderr) = (self.host(), Vec::new(), Vec::new());
        let ended = Box::pin(connect.capture(&Run::new(Connect::NAME, host.started), &host, Streams { stdout: &mut stdout, stderr: &mut stderr })).await?;
        let printed = String::from_utf8(stdout)?;
        let outcomes = printed.lines().collect::<Vec<_>>();
        let outcomes = outcomes.split_inclusive(|line| line.starts_with("= ")).filter_map(|lines| lines.split_last()).map(|(state, rows)| match state.trim_start_matches("= ") {
            "00000" => Ok(rows.join("\n")),
            refused => Err(refused.to_owned()),
        });
        match (&ended.status, <[_; N]>::try_from(outcomes.collect::<Vec<_>>())) {
            (Some(ExitStatus::Exited(0)), Ok(outcomes)) => Ok(outcomes),
            (_, outcomes) => Err(format!("{request} answered {outcomes:?} and ended {ended:?}\n{}", String::from_utf8_lossy(&stderr)).into()),
        }
    }

    async fn administrator(&self, request: &str) -> Result<PgPool, Box<dyn Error>> {
        let held = self.services.stored(ServiceKind::Resource(ResourceKind::Postgres)).await?;
        let address = endpoints(&held)?;
        Ok(PgPoolOptions::new().max_connections(1).connect_with(options(address.server, "postgres", address.password, &role(request))).await?)
    }
}

// --- [FIXTURES] ------------------------------------------------------------------------

fn role(request: &str) -> String { request.replace('.', "_") }

fn identity(request: &str, database: &str) -> String { format!("{0}/{0}@{1}", role(request), role(database)) }

fn send(queue: &str, from: &str) -> String { format!("jobs.send('{queue}', json_build_object('from', '{from}'))") }

fn sent(queue: &str, from: &str) -> String { format!("SELECT {}::text", send(queue, from)) }

fn signal(queue: &str, from: &str) -> String { format!("SELECT jobs.signal('{queue}', '{from}', '{{}}')::text") }

fn leased(queue: &str) -> String { format!("SELECT message->>'from' FROM jobs.lease('{queue}', ARRAY(SELECT uuidv7() FROM generate_series(1, 10)), 5, '1 min', NULL)") }

fn consumed(queue: &str) -> String { format!("{} WHERE jobs.complete(id, delivery) ORDER BY message->>'from'", leased(queue)) }

async fn receipt(administrator: &PgPool, queue: &str, from: &str) -> Result<String, sqlx::Error> {
    sqlx::query_scalar("SELECT id::text FROM jobs.job WHERE queue = $1 AND message->>'from' = $2").bind(queue).bind(from).fetch_one(administrator).await
}

// --- [TESTS] ---------------------------------------------------------------------------

#[tokio::test]
async fn direct_queue_listeners_keep_their_session_when_pooled_transactions_change_backends() -> Result<(), Box<dyn Error>> {
    let apps = [("shop", "basket: queue('uploads')"), ("media", "inbox: receive(queue('uploads'))"), ("api", "db: postgres(), outgoing: queue('uploads'), tasks: queue()")];
    let mut backend = Backend::new("host-queue-sessions", &apps).await?;
    backend.project(&apps).await?;
    let held = backend.services.stored(ServiceKind::Resource(ResourceKind::Postgres)).await?;
    let address = endpoints(&held)?;
    let observed = async |client: &mut PgConnection| {
        let row = sqlx::raw_sql("SELECT pg_backend_pid(), EXISTS(SELECT FROM pg_listening_channels() channel WHERE channel = 'ready')").fetch_one(client).await?;
        Ok::<_, sqlx::Error>((row.try_get::<i32, _>(0)?, row.try_get::<bool, _>(1)?))
    };
    for request in ["shop.basket", "media.inbox", "api.outgoing", "api.tasks"] {
        let resource = backend.resources.get(request).ok_or(request)?;
        let mut listener = PgConnection::connect(&resource.url).await?;
        let mut pooled = PgConnection::connect(&resource.pool_url).await?;
        sqlx::raw_sql("LISTEN ready").execute(&mut listener).await?;
        let (session, _) = observed(&mut listener).await?;
        let (replaced, _) = observed(&mut pooled).await?;
        assert!(address.reconnect_pooler(None, Duration::from_secs(20)).await?);
        assert_ne!(observed(&mut pooled).await?.0, replaced, "{request} keeps its pool client across a server reconnect");
        assert_eq!(observed(&mut listener).await?, (session, true), "{request} keeps its listening session across a pool reconnect");
        listener.close().await?;
        pooled.close().await?;
    }
    Ok(())
}

#[rstest]
#[tokio::test]
async fn senders_without_databases_can_publish_only_to_their_own_queues(#[values(Route::Connect, Route::Direct, Route::Pooled)] route: Route) -> Result<(), Box<dyn Error>> {
    struct Publication {
        sender: &'static str,
        receiver: &'static str,
        database: &'static str,
        queue: &'static str,
        foreign: &'static str,
        refusal: &'static str,
    }
    let apps = [
        ("media", "inbox: receive(queue('uploads'))"),
        ("notify", "outgoing: queue('uploads')"),
        ("shop", "basket: queue('orders')"),
        ("desk", "returns: receive(queue('refunds'), { database: 'ledger' }), archive: postgres(), ledger: postgres(), sales: receive(queue('orders'), { database: 'ledger' })"),
        ("clinic", "credits: queue('refunds')"),
    ];
    let mut backend = Backend::new("host-access-sender", &apps).await?;
    if matches!(route, Route::Connect) {
        backend.declare(&apps[..2]).await?;
        let alone = backend.connect("notify.outgoing", [IDENTITY.to_owned(), JOBS.to_owned()]).await?;
        assert_eq!(alone, [Ok(identity("notify.outgoing", "media.inbox")), Err("42501".to_owned())], "notify.outgoing before adding other consumers");
    }
    backend.project(&apps).await?;
    let grants = "SELECT string_agg(proname, ',' ORDER BY proname) FROM pg_proc WHERE pronamespace = 'jobs'::regnamespace AND has_function_privilege(oid, 'EXECUTE')";
    for Publication { sender, receiver, database, queue, foreign, refusal } in [
        Publication { sender: "notify.outgoing", receiver: "media.inbox", database: "media.inbox", queue: "uploads", foreign: "orders", refusal: "JB002" },
        Publication { sender: "shop.basket", receiver: "desk.sales", database: "desk.ledger", queue: "orders", foreign: "refunds", refusal: "42501" },
        Publication { sender: "clinic.credits", receiver: "desk.returns", database: "desk.ledger", queue: "refunds", foreign: "orders", refusal: "42501" },
    ] {
        let admin = backend.administrator(database).await?;
        let own = backend.queue(sender, queue, "sender")?;
        let inbox = backend.queue(receiver, queue, "receiver")?;
        let statements = [IDENTITY.to_owned(), grants.to_owned(), sent(own, sender), signal(own, sender), sent(foreign, sender), signal(foreign, sender), JOBS.to_owned(), leased(own)];
        let [login, granted, accepted, signaled, foreign_send, foreign_signal, read, lease] = backend.run(route, sender, statements).await?;
        assert_eq!([login, granted], [Ok(identity(sender, database)), Ok("send,signal".to_owned())], "{sender} login and grants on {route}");
        assert_eq!([foreign_send, foreign_signal], [Err(refusal.to_owned()), Err(refusal.to_owned())], "{sender} cannot publish to {foreign} on {route}");
        assert_eq!([read, lease], [Err("42501".to_owned()), Err("42501".to_owned())], "{sender} cannot read or lease jobs on {route}");
        assert_eq!([accepted, signaled], [Ok(receipt(&admin, queue, sender).await?), Ok("0".to_owned())], "{sender} sends and signals {queue} on {route}");
        let signals = sqlx::query_scalar::<_, String>("SELECT queue FROM jobs.signal WHERE name = $1").bind(sender).fetch_all(&admin).await?;
        assert_eq!(signals, [queue], "{sender} signals only {queue} on {route}");
        let delivered = backend.run(route, receiver, [IDENTITY.to_owned(), consumed(inbox)]).await?;
        assert_eq!(delivered, [Ok(identity(database, database)), Ok(sender.to_owned())], "{receiver} receives {queue} from {sender} on {route}");
        admin.close().await;
    }
    Ok(())
}

#[rstest]
#[tokio::test]
async fn sends_commit_and_roll_back_with_writes_to_the_selected_database(#[values(Route::Connect, Route::Direct, Route::Pooled)] route: Route) -> Result<(), Box<dyn Error>> {
    struct Source<'pool> {
        database: &'static str,
        sender: &'static str,
        queue: &'static str,
        lease_refusal: &'static str,
        destination: &'pool PgPool,
        other: &'pool PgPool,
    }
    let apps = [
        ("billing", "ledger: postgres(), notices: queue('uploads', { database: 'audit' }), audit: postgres(), charges: queue('invoices', { database: 'ledger' })"),
        ("media", "store: postgres(), inbox: receive(queue('uploads'))"),
        ("api", "outgoing: queue('uploads'), tasks: queue(), db: postgres()"),
        ("desk", "sales: receive(queue('invoices'))"),
    ];
    let mut backend = Backend::new("host-access-source", &apps).await?;
    backend.project(&apps).await?;
    let media = backend.administrator("media.store").await?;
    let desk = backend.administrator("desk.sales").await?;
    for Source { database, sender, queue, lease_refusal, destination, other } in [
        Source { database: "api.db", sender: "api.outgoing", queue: "uploads", lease_refusal: "JB005", destination: &media, other: &desk },
        Source { database: "billing.audit", sender: "billing.notices", queue: "uploads", lease_refusal: "42501", destination: &media, other: &desk },
        Source { database: "billing.ledger", sender: "billing.charges", queue: "invoices", lease_refusal: "42501", destination: &desk, other: &media },
    ] {
        let source = backend.administrator(database).await?;
        let created = backend.run(route, database, ["CREATE TABLE upload (sender text PRIMARY KEY, receipt uuid NOT NULL)".to_owned()]).await?;
        assert_eq!(created, [Ok(String::new())], "{database} owns its writes on {route}");
        sqlx::raw_sql(AssertSqlSafe(format!(
            "CREATE VIEW submitted AS SELECT sender, queue, message->>'from' AS origin FROM upload JOIN jobs.outbox ON receipt = id;
             GRANT SELECT ON submitted TO {}",
            role(database)
        )))
        .execute(&source)
        .await?;
        let own = backend.queue(sender, queue, "sender")?;
        let transaction = |from: &str, end: &str| {
            let submitted = send(own, from);
            format!("BEGIN; INSERT INTO upload VALUES ('{from}', {submitted}); SELECT sender || '/' || queue || '/' || origin FROM submitted WHERE sender = '{from}'; {end}")
        };
        let undone = format!("{sender} undone");
        let statements = [IDENTITY.to_owned(), transaction(sender, "COMMIT"), transaction(&undone, "ROLLBACK"), leased(own)];
        let [login, committed, rolled_back, lease] = backend.run(route, sender, statements).await?;
        assert_eq!([login, lease], [Ok(identity(database, database)), Err(lease_refusal.to_owned())], "{sender} uses {database} but cannot lease {queue} on {route}");
        let staged = |from: &str| Ok(format!("{from}/{queue}/{from}"));
        assert_eq!([committed, rolled_back], [staged(sender), staged(&undone)], "{sender} stages each row with one message on {route}");
        let [saved] = backend.run(route, database, ["SELECT receipt::text FROM upload".to_owned()]).await?;
        let pending = sqlx::query_as::<_, (String, String, String)>("SELECT queue, message->>'from', id::text FROM jobs.outbox WHERE acknowledged_at IS NULL").fetch_all(&source).await?;
        assert_eq!(pending, [(queue.to_owned(), sender.to_owned(), saved?)], "{database} and {sender} agree on a single commit on {route}");
        assert_eq!(relay(&source, other).await?, Vec::<String>::new(), "{sender} cannot deliver to another receiver");
        assert_eq!(relay(&source, destination).await?, ["accepted"], "{sender} delivers to {queue}");
        source.close().await;
    }
    let tasks = backend.queue("api.tasks", "api_tasks", "private")?;
    let local = backend.run(route, "api.tasks", [IDENTITY.to_owned(), sent(tasks, "api.tasks"), consumed(tasks)]).await?;
    let api = backend.administrator("api.db").await?;
    assert_eq!(local, [Ok(identity("api.db", "api.db")), Ok(receipt(&api, tasks, "api.tasks").await?), Ok("api.tasks".to_owned())], "private queue on {route}");
    for (receiver, database, queue, expected) in [("media.inbox", "media.store", "uploads", "api.outgoing\nbilling.notices"), ("desk.sales", "desk.sales", "invoices", "billing.charges")] {
        let inbox = backend.queue(receiver, queue, "receiver")?;
        let delivered = backend.run(route, receiver, [IDENTITY.to_owned(), consumed(inbox)]).await?;
        assert_eq!(delivered, [Ok(identity(database, database)), Ok(expected.to_owned())], "{receiver} consumes only committed {queue} on {route}");
    }
    tokio::join!(api.close(), media.close(), desk.close());
    Ok(())
}
