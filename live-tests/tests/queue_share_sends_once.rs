//! Slice S9 of `docs/research/phase-06-plan.md`: the queue and stream shares of a PostgreSQL development part, from a document resolved to each
//! queue's home and each stream's database, planned and carried out through the share procedure, hold the work schema, its rows, and the roles
//! decisions 283, 559, 560, 562, and 572 state; a send committed in one app's database arrives once in its receiver's through the mover's
//! transfer (decision 324), a stream's send reaches its log, a sender holding no database sends through `send` alone, and a second plan takes
//! nothing.
//!
//! Docker of this computer is the daemon of the `docker` program's current context, Colima's on a Mac. The case's backend is
//! `zirbana-trial-front-06-s9-sends` with its store in a temporary folder, and it removes every container, network, and volume under its project's
//! name before it starts and after it ends. Its part runs this repository's PostgreSQL image by its pin, pulled by its routes or built to the
//! pin's digest.

use core::error::Error;
use core::num::NonZero;
use core::{iter, slice};
use std::borrow::Cow;
use std::collections::BTreeSet;
use std::io;
use std::path::Path;
use std::process::Stdio;

use bollard::query_parameters::{RemoveContainerOptions, RemoveVolumeOptions};
use nonempty_collections::NEVec;
use rand::rand_core::UnwrapErr;
use rand::rngs::SysRng;
use secrecy::ExposeSecret as _;
use sqlx::postgres::{PgConnectOptions, PgPoolOptions, PgSslMode};
use sqlx::{Connection as _, PgConnection, PgPool};
use tokio::process::Command;
use zirbana_catalog::{Category, Machine, Member, machine, secrets};
use zirbana_drivers::docker::{Docker, DriverError, changed, daemon, observed, reached};
use zirbana_drivers::procedure::{Plan, ShareError, carried, planned};
use zirbana_executor::applied;
use zirbana_planner::docker::{HeldError, PartError, Project, network, part, project, published};
use zirbana_planner::share::{Row, Step, Wanted, mover, worked};
use zirbana_resolver::{Instance, Resources, Share, ShareKind, resolved, spelled};
use zirbana_store::{Asked, Holds, Part, Record, StoreError, drawn, ported, shared, updated};
use zirbana_types::{Name, Os, Refusal};
use zirbana_worker::{Disposition, transfer};

/// What the case fails at before it asserts.
#[derive(Debug, thiserror::Error)]
enum Unstarted {
    #[error("apply failed: {0:?}")]
    Applied(NEVec<DriverError>),
    #[error("a wanted name is held outside the project: {0:?}")]
    Held(NEVec<HeldError>),
    #[error("refused: {0:?}")]
    Refused(NEVec<Refusal>),
    #[error(transparent)]
    Document(#[from] zirbana_document::DocumentError),
    #[error(transparent)]
    Part(#[from] PartError),
    #[error(transparent)]
    Store(#[from] StoreError),
    #[error(transparent)]
    Driver(#[from] DriverError),
    #[error(transparent)]
    Share(#[from] ShareError),
    #[error(transparent)]
    Refusal(#[from] Refusal),
    #[error(transparent)]
    Sql(#[from] sqlx::Error),
    #[error(transparent)]
    Worker(#[from] zirbana_worker::PostgresError),
    #[error(transparent)]
    Docker(#[from] bollard::errors::Error),
    #[error(transparent)]
    Io(#[from] io::Error),
}

/// The system Docker runs its guest on, or runs on.
const SYSTEM: Os = cfg_select! {
    target_os = "macos" => Os::Macos,
    _ => Os::Linux,
};

/// Removes every container, network, and volume under the project's name, each Docker no longer holds removed already.
async fn cleared(docker: &Docker, backend: &Name) -> Result<(), Unstarted> {
    fn gone<T>(call: Result<T, bollard::errors::Error>) -> Result<(), bollard::errors::Error> {
        match call {
            Ok(_) | Err(bollard::errors::Error::DockerResponseServerError { status_code: 404, message: _ }) => Ok(()),
            Err(error) => Err(error),
        }
    }
    let (held, networks, listed, volumes) = observed(docker, backend).await?;
    let forced = || Some(RemoveContainerOptions { force: true, v: true, ..RemoveContainerOptions::default() });
    let named = held.iter().filter_map(|container| container.name.clone()).chain(listed.into_iter().flat_map(|listed| listed.names.into_iter().flatten()));
    for name in named {
        gone(docker.remove_container(name.trim_start_matches('/'), forced()).await)?;
    }
    let project = network(&project(backend)).name;
    for name in networks.iter().filter_map(|bridge| bridge.name.as_deref()).filter(|name| *name == project) {
        gone(docker.remove_network(name).await)?;
    }
    for volume in volumes.iter().filter(|volume| volume.name.strip_prefix(project.as_str()).is_some_and(|rest| rest.starts_with('.'))) {
        gone(docker.remove_volume(&volume.name, None::<RemoveVolumeOptions>).await)?;
    }
    Ok(())
}

/// One database share as the planner reads it: its owner, its spelling, its extensions, its rows, and its senders' roles.
struct Database {
    share: Share,
    spelling: String,
    rows: Vec<Row>,
    senders: Vec<String>,
}

/// The part of the case, started over a store of its own, its record holding each asked login's password.
struct Started {
    docker: Docker,
    backend: Name,
    record: Record,
    _store: tempfile::TempDir,
}

#[tokio::test]
async fn a_send_committed_in_one_apps_database_arrives_once_in_its_receivers() -> Result<(), Box<dyn Error>> {
    /// Rows one transfer moves at most.
    const BOUND: NonZero<u32> = NonZero::new(100).unwrap();
    /// Each database share the document's `local` resolves to, on the one PostgreSQL instance it derives.
    fn databases(text: &str) -> Result<Vec<Database>, Unstarted> {
        let document = zirbana_document::decoded(text.replace("<version>", env!("CARGO_PKG_VERSION")).as_bytes())?;
        let Resources { containers: _, daemons: _, instances } = resolved(&document, SYSTEM).map_err(Unstarted::Refused)?;
        let shares = instances.into_iter().flat_map(|Instance { category: _, shares, placed: _ }| shares);
        let databases = shares.filter_map(|share| match &share.kind {
            ShareKind::Database { extensions: _, structure: _, work, senders } => {
                let (rows, senders) = worked(work, senders);
                let spelling = spelled(&share.owner, Category::RelationalDatabase);
                Some(Database { share, spelling, rows, senders })
            }
            ShareKind::Bucket | ShareKind::Prefix | ShareKind::Project => None,
        });
        Ok(databases.collect())
    }
    /// Clears the project of `backend`, starts its PostgreSQL part as `up` does, its secrets and ports drawn and kept under the store's lock, and
    /// draws the password of each of `asks`, the socket the daemon of the `docker` program's current context.
    async fn begun(backend: &str, asks: Vec<String>) -> Result<Started, Unstarted> {
        /// Changes of one step carried out at once.
        const CHANGES: NonZero<usize> = NonZero::new(2).unwrap();
        let output = Command::new("docker").args(["context", "inspect", "--format", "{{.Endpoints.docker.Host}}"]).stderr(Stdio::inherit()).output().await?;
        let host = String::from_utf8(output.stdout).map_err(io::Error::other)?;
        let socket = host.trim_end().strip_prefix("unix://").ok_or_else(|| io::Error::other(format!("the current context names {host}, which is no Unix socket")))?;
        let (docker, store) = (reached(Path::new(socket))?, tempfile::Builder::new().prefix("zirbana-trial-front-06-s9-").tempdir()?);
        let (backend, instance, (category, member)) = (Name::try_new(backend)?, Name::try_new("postgres")?, (Category::RelationalDatabase, Member::Postgres));
        cleared(&docker, &backend).await?;
        let (held, networks, listed, volumes) = observed(&docker, &backend).await?;
        let (names, publishing) = (volumes.iter().map(|volume| volume.name.clone()).collect::<BTreeSet<_>>(), published(&held));
        let read = secrets(category, member).ok_or_else(|| io::Error::other("the catalog gives PostgreSQL no machine form"))?;
        let (owned, volume) = (instance.clone(), format!("zirbana.{backend}.local.{instance}"));
        let record = updated(store.path(), &backend, move |record| {
            let drawn = drawn(record, &[Part { instance: owned.clone(), volume: &volume, secrets: read }], &names, UnwrapErr(SysRng)).map_err(StoreError::Lost)?;
            let secrets = drawn.instances.get(&owned).map(|drew| &drew.secrets).ok_or_else(|| io::Error::other("the store drew no record of the instance"))?;
            let Machine { server, pooler } = machine(category, member, &owned, secrets).ok_or_else(|| io::Error::other("the store drew no secret the member reads"))?;
            let ports = [Some(server.port), pooler.map(|pooler| pooler.port)].into_iter().flatten().map(|port| (&owned, port.get())).collect::<Vec<_>>();
            let asked = asks.iter().map(|spelling| Asked { spelling, holds: Holds::Login }).collect::<Vec<_>>();
            Ok(shared(&ported(&drawn, ports, &publishing)?.0, &owned, &asked, UnwrapErr(SysRng)))
        })
        .await?;
        let kept = record.instances.get(&instance).ok_or_else(|| io::Error::other("the store kept no record of the instance"))?;
        let formed = machine(category, member, &instance, &kept.secrets).ok_or_else(|| io::Error::other("the store kept no secret the member reads"))?;
        let image = zirbana_planner::docker::image(member, &daemon(&docker).await?)?;
        let part = part(&Project { name: &project(&backend), session: &project(&backend) }, &instance, &image, formed, &kept.ports, &[], SYSTEM)?;
        let steps = zirbana_planner::docker::planned(&project(&backend), &[], slice::from_ref(&part), &held, &networks, &listed, &volumes).map_err(Unstarted::Held)?;
        Box::pin(applied(async |change| Box::pin(changed(&docker, change)).await, CHANGES, steps)).await.map_err(Unstarted::Applied)?;
        Ok(Started { docker, backend, record, _store: store })
    }
    /// A session at the part's server as `role` on `database`, under the password the record keeps for it.
    async fn login(record: &Record, role: &str, database: &str) -> Result<PgConnection, Unstarted> { Ok(PgConnection::connect_with(&options(record, role, database)?).await?) }
    /// A pool of one session at the part's server as `role` on `database`, which the worker's mover steps take.
    async fn pool(record: &Record, role: &str, database: &str) -> Result<PgPool, Unstarted> { Ok(PgPoolOptions::new().max_connections(1).connect_with(options(record, role, database)?).await?) }
    /// The options of a session at the part's server as `role` on `database`.
    fn options(record: &Record, role: &str, database: &str) -> Result<PgConnectOptions, Unstarted> {
        let held = record.instances.values().next().ok_or_else(|| io::Error::other("no record of the instance"))?;
        let password = held.shares.values().find_map(|share| share.secrets.get(role)).ok_or_else(|| io::Error::other(format!("no password of {role}")))?;
        let port = held.ports.get(&5432).copied().ok_or_else(|| io::Error::other("no port kept for 5432"))?;
        Ok(PgConnectOptions::new_without_pgpass().host("127.0.0.1").port(port).username(role).password(password.expose_secret()).database(database).ssl_mode(PgSslMode::Disable))
    }
    /// The SQLSTATE of a refusal, or none where the call passed.
    fn code<T>(outcome: Result<T, sqlx::Error>) -> Result<Option<String>, sqlx::Error> {
        match outcome {
            Ok(_) => Ok(None),
            Err(sqlx::Error::Database(answer)) => Ok(answer.code().map(Cow::into_owned)),
            Err(other) => Err(other),
        }
    }
    // `api` holds a database, sends `uploads`, and holds the stream `events`; `media` receives `uploads` and holds no database, so the queue
    // commits in a database of its own; `notify` holds none and sends `uploads` under a role of its own there.
    const TEXT: &str = r#"{"schema":"<version>","backend":"zirbana-trial-front-06-s9-sends","apps":[
        {"id":"app:api","source":{"node":{"folder":"./apps/api"}},"needs":{"db":{"postgres":{}},"uploads":{"queue":{"name":"uploads","retention":"3d"}},"events":{"stream":{"retention":"5d"}}}},
        {"id":"app:media","source":{"node":{"folder":"./apps/media"}},"needs":{"inbox":{"receive":{"queue":{"queue":{"name":"uploads","retention":"3d"}}}}}},
        {"id":"app:notify","source":{"node":{"folder":"./apps/notify"}},"needs":{"uploads":{"queue":{"name":"uploads","retention":"3d"}}}}]}"#;
    let databases = databases(TEXT)?;
    let asks = databases.iter().flat_map(|database| {
        let moving = (!database.rows.is_empty()).then(|| mover(&database.spelling));
        iter::once(database.spelling.clone()).chain(moving).chain(database.senders.iter().cloned())
    });
    let case = begun("zirbana-trial-front-06-s9-sends", asks.collect()).await?;
    let outcome = async {
        let held = case.record.instances.get(&Name::try_new("postgres")?).ok_or_else(|| io::Error::other("no record of the instance"))?;
        let none = BTreeSet::new();
        let wanted = databases
            .iter()
            .map(|database| Wanted { owner: &database.share.owner, spelling: &database.spelling, extensions: &none, folder: None, replicas: 1, work: &database.rows, senders: &database.senders })
            .collect::<Vec<_>>();
        let first = planned(Member::Postgres, held, &wanted).await?;
        carried(held, &first).await?;
        let second = planned(Member::Postgres, held, &wanted).await?;
        // `api`'s upload row and its send commit together, a rolled-back send is never sent, and a stream's send goes into the same outbox.
        let mut api = login(&case.record, "api_db", "api_db").await?;
        sqlx::raw_sql("CREATE TABLE upload (id int)").execute(&mut api).await?;
        let mut together = api.begin().await?;
        sqlx::raw_sql("INSERT INTO upload VALUES (1)").execute(&mut *together).await?;
        sqlx::query("SELECT zirbana.send('uploads', '{\"id\":1}'::json, 'one')").execute(&mut *together).await?;
        sqlx::query("SELECT zirbana.send('api_events', '{\"kind\":\"uploaded\"}'::json)").execute(&mut *together).await?;
        together.commit().await?;
        let mut undone = api.begin().await?;
        sqlx::query("SELECT zirbana.send('uploads', '{\"id\":2}'::json)").execute(&mut *undone).await?;
        undone.rollback().await?;
        api.close().await?;
        // `notify`'s role sends into the home and reaches nothing else of the work schema.
        let mut notify = login(&case.record, "notify_uploads", "media_inbox").await?;
        let sent = code(sqlx::query("SELECT zirbana.send('uploads', '{\"id\":3}'::json)").execute(&mut notify).await)?;
        let read = code(sqlx::query("SELECT count(*) FROM zirbana.job").execute(&mut notify).await)?;
        let keyed = code(sqlx::query("SELECT zirbana.key(uuidv7(), 'a')").execute(&mut notify).await)?;
        notify.close().await?;
        // The mover moves `api`'s outbox into each home, and once more after every acknowledgment is undone, which its receipts answer.
        let (source, home, log) =
            (pool(&case.record, "api_db_mover", "api_db").await?, pool(&case.record, "media_inbox_mover", "media_inbox").await?, pool(&case.record, "api_events_mover", "api_events").await?);
        let moved = (transfer(&source, &home, BOUND).await?, transfer(&source, &log, BOUND).await?);
        let again = transfer(&source, &home, BOUND).await?;
        sqlx::raw_sql("UPDATE zirbana.outbox SET acked_at = NULL, accepted = NULL").execute(&source).await?;
        let retaken = transfer(&source, &home, BOUND).await?;
        let logged = zirbana_worker::log(&log, "api_events", BOUND).await?;
        // `media`'s role leases each job its home holds, once each.
        let mut media = login(&case.record, "media_inbox", "media_inbox").await?;
        let lease = "SELECT message FROM zirbana.lease('uploads', 5, '30 seconds')";
        let mut messages = Vec::new();
        while let Some(message) = sqlx::query_scalar::<_, String>(lease).fetch_optional(&mut media).await? {
            messages.push(message);
        }
        media.close().await?;
        let mut events = login(&case.record, "api_events", "api_events").await?;
        let entries = sqlx::query_scalar::<_, String>("SELECT payload::text FROM zirbana.log").fetch_all(&mut events).await?;
        events.close().await?;
        let mut admin = login(&case.record, "api_db", "api_db").await?;
        let rows = sqlx::query_as::<_, (String, bool, bool, Option<String>)>("SELECT name, home, stream, receiver FROM zirbana.queue ORDER BY name").fetch_all(&mut admin).await?;
        admin.close().await?;
        for pool in [source, home, log] {
            pool.close().await;
        }
        Ok::<_, Unstarted>((first, second, (sent, read, keyed), (moved, again, retaken, logged), messages, entries, rows))
    }
    .await;
    // Each assertion follows the sweep, so a failing one leaves nothing of the case on Docker.
    let swept = cleared(&case.docker, &case.backend).await;
    let (first, second, notified, transfers, messages, entries, rows) = outcome?;
    swept?;
    let spellings = databases.iter().map(|database| database.spelling.as_str()).collect::<Vec<_>>();
    assert_eq!(spellings, ["api_db", "api_events", "media_inbox"], "decisions 559 and 572: `api`'s database, the stream's, and the received queue's own");
    let steps = |plan: &Plan| match plan {
        Plan::Databases(steps) => steps
            .iter()
            .filter(|step| match step {
                Step::Install { database: _, mover: _ } | Step::Queue { database: _, row: _ } | Step::Use { database: _, role: _ } | Step::Send { database: _, role: _ } => true,
                Step::CreateRole { role: _ }
                | Step::ResetPassword { role: _ }
                | Step::EnableLogin { role: _ }
                | Step::Retire { role: _ }
                | Step::CreateDatabase { name: _, owner: _ }
                | Step::Own { database: _, owner: _ }
                | Step::Grant { database: _, owner: _ }
                | Step::Bound { database: _, bound: _ }
                | Step::CreateExtension { database: _, name: _ }
                | Step::Apply { database: _, files: _, hash: _ } => false,
            })
            .count(),
        Plan::Users(_) | Plan::Buckets(_) => usize::MAX,
    };
    // Three schemas, `api_db`'s two outbox rows and each other database's home row, three runtime roles' use, and `notify`'s grant.
    assert_eq!((steps(&first), second), (3 + 4 + 3 + 1, Plan::Databases(Vec::new())), "decision 560: the work schema planned whole, and a second plan takes nothing");
    assert_eq!(notified, (None, Some("42501".to_owned()), Some("42501".to_owned())), "decision 283: a sender's role calls `send` and reaches no table and no other function, not even a pure one");
    let (moved, again, retaken, logged) = transfers;
    assert_eq!(
        (moved, again, retaken, logged),
        ((vec![Disposition::Job], vec![Disposition::Job]), Vec::new(), vec![Disposition::Duplicate], 1),
        "decisions 324, 561, and 562: the committed send moves once, nothing moves twice, a row taken again answers `duplicate`, and the stream's entry reaches its log"
    );
    assert_eq!(messages, [r#"{"id":1}"#, r#"{"id":3}"#], "decision 324: the committed send and the sender's arrive once each, and the rolled-back one never");
    assert_eq!(entries, [r#"{"kind":"uploaded"}"#], "decision 572: the stream's one entry");
    let row = |name: &str, stream, receiver: &str| (name.to_owned(), false, stream, Some(receiver.to_owned()));
    assert_eq!(rows, [row("api_events", true, "api"), row("uploads", false, "media")], "decision 560: `api_db`'s outbox rows, each naming its home's app");
    Ok(())
}
