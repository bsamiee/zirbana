use core::{assert_matches, error::Error, future::pending, pin::pin, time::Duration};
use std::{collections::BTreeMap, io, sync::Arc};

use futures::future::{AbortHandle, Abortable, Aborted, OptionFuture};
use jiff::Timestamp;
use rstest::rstest;
use secrecy::SecretString;
use sqlx::{AssertSqlSafe, Connection, PgConnection};
use tempfile::TempDir;
use tokio::sync::watch;
use tokio::time::{sleep, timeout};
use zirbana_docker::{Docker, Host};
use zirbana_docker_tests::{Service, docker};
use zirbana_faults::{Failpoint, Fault, Pause, wire};
use zirbana_postgres::PostgresError;
use zirbana_postgres::docker::{ArchiveClient, Container, Instance, IsolatedServer, Reached, RecoveryEnd, Restoration, Successor, SuccessorStage, UnarchivedWal};
use zirbana_postgres::installation::ADMINISTRATOR;
use zirbana_postgres::pgbackrest::{Archive, Archiving, BackupKind, LocalLock, Recovery, Target, Unrecoverable};
use zirbana_postgres::roles::{Login, ValidLogins};
use zirbana_postgres_tests::{OwnServer, archive_in, image, login, sqlstate};

// --- [VALUES] --------------------------------------------------------------------------

const DATA: &str = "/var/lib/postgresql/19";

// --- [TYPES] ---------------------------------------------------------------------------

struct Shop {
    own: OwnServer,
    archiving: Archiving,
    locks: TempDir,
    current: SecretString,
    before_drop: Timestamp,
    after_drop: Timestamp,
}

impl Shop {
    async fn new() -> Result<Self, Box<dyn Error>> {
        let (store, archiving) = archive_in(Service::rustfs, Duration::from_secs(2))?;
        let (own, locks) = (OwnServer::archived(&store, &archiving).await?, tempfile::tempdir()?);
        execute(&own, "postgres", &["CREATE ROLE writer LOGIN PASSWORD 'former'", "CREATE ROLE visitor LOGIN PASSWORD 'former'", "CREATE ROLE retired LOGIN PASSWORD 'former'"]).await?;
        execute(&own, "postgres", &["CREATE DATABASE shop OWNER writer", "CREATE DATABASE large", "CREATE DATABASE staged"]).await?;
        execute(&own, "large", &["CREATE TABLE measure AS SELECT generate_series(1, 100000) AS id"]).await?;
        execute(&own, "staged", &["CREATE TABLE origin AS SELECT 'staged'::text AS name"]).await?;
        execute(&own, "shop", &["CREATE TABLE note (id int PRIMARY KEY, text text); INSERT INTO note SELECT id, 'kept' FROM generate_series(1, 37) id; ALTER TABLE note OWNER TO writer"]).await?;
        let lock = LocalLock::acquire(locks.path(), archiving.stanza.clone())?;
        own.server().back_up(&archiving, &lock, Some(BackupKind::Full)).await?.ok_or("the server took no base backup")?;
        lock.release()?;
        sleep(Duration::from_millis(1100)).await;
        execute(&own, "postgres", &["ALTER DATABASE large RENAME TO small", "ALTER DATABASE staged RENAME TO large"]).await?;
        execute(&own, "shop", &["INSERT INTO note VALUES (38, 'after the backup')"]).await?;
        let before_drop = now(&own).await?;
        execute(&own, "shop", &["DROP TABLE note", "ALTER ROLE visitor PASSWORD 'changed'", "DROP ROLE retired"]).await?;
        let after_drop = now(&own).await?;
        execute(&own, "postgres", &["CREATE TABLE later ()"]).await?;
        Ok(Self { own, archiving, locks, current: "current".into(), before_drop, after_drop })
    }

    fn logins(&self, roles: &[&'static str]) -> ValidLogins<'_> {
        let roles = roles.iter().map(|&user| Login { user, password: &self.current }).collect();
        ValidLogins { administrator: Login { user: ADMINISTRATOR, password: &self.own.password }, roles, .. }
    }

    fn lock(&self) -> io::Result<LocalLock> { LocalLock::acquire(self.locks.path(), self.archiving.stanza.clone()) }

    fn server_in<'server>(&'server self, data_directory: &'server str) -> Instance<'server> {
        let server = self.own.server();
        Container { data_directory, ..server.container() }.server(*server)
    }

    async fn recovery(&self, at: Timestamp) -> Result<Recovery, Box<dyn Error>> {
        let (server, target) = (self.own.server(), Target::Instant { at, timeline: None });
        let archived = async {
            loop {
                match target.resolve(&server.archive(&self.archiving.stanza, &Archive::default()).await?) {
                    Err(Unrecoverable::Outside { .. }) => sleep(Duration::from_millis(200)).await,
                    resolved => break Ok(resolved?),
                }
            }
        };
        timeout(Duration::from_secs(60), archived).await?
    }

    async fn rows(&self) -> Result<Option<i64>, Box<dyn Error>> {
        let mut session = self.own.login(self.own.ports[0], "postgres", "shop").await?;
        let rows = sqlx::query_scalar("SELECT count(*) FROM note").fetch_one(&mut session).await;
        session.close().await?;
        match rows {
            Err(sqlx::Error::Database(answer)) if answer.code().as_deref() == Some("42P01") => Ok(None),
            rows => Ok(Some(rows?)),
        }
    }

    fn folders(&self) -> Result<Vec<String>, Box<dyn Error>> {
        let listed = docker(&["exec", &self.own.container(), "find", DATA, "-mindepth", "1", "-maxdepth", "1", "-type", "d"], "")?;
        Ok(listed.lines().map(str::to_owned).collect())
    }
}

// --- [CUTS]

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Moment {
    Prepared,
    Exchanging,
    Installed,
}

impl Moment {
    fn shows_in(self, method: &str, path: &str) -> bool {
        match self {
            Self::Exchanging => path.ends_with("/rename"),
            Self::Prepared | Self::Installed => path.contains("/containers/") && (method == "DELETE" || path.ends_with("/create")),
        }
    }
}

// --- [FIXTURES] ------------------------------------------------------------------------

async fn execute(own: &OwnServer, database: &str, statements: &[&str]) -> Result<(), sqlx::Error> {
    let mut session = own.login(own.ports[0], "postgres", database).await?;
    for statement in statements {
        sqlx::raw_sql(AssertSqlSafe((*statement).to_owned())).execute(&mut session).await?;
    }
    session.close().await
}

async fn now(own: &OwnServer) -> Result<Timestamp, Box<dyn Error>> {
    let mut session: PgConnection = own.login(own.ports[0], "postgres", "postgres").await?;
    Ok(sqlx::query_scalar::<_, String>("SELECT to_json(clock_timestamp()) #>> '{}'").fetch_one(&mut session).await?.parse()?)
}

async fn has_note(isolated: IsolatedServer<'_>) -> Result<Vec<bool>, PostgresError> { isolated.read("shop", "SELECT to_jsonb(to_regclass('note') IS NOT NULL)").await }

async fn through<T>(
    server: &Instance<'_>,
    point: &Arc<Failpoint>,
    is_effect: impl Fn(&str, &str) -> bool + Clone + Send + Sync + 'static,
    change: impl AsyncFnOnce(Instance<'_>) -> Result<T, PostgresError>,
) -> Result<Option<Result<T, PostgresError>>, Box<dyn Error>> {
    let (folder, container) = (TempDir::new_in("/tmp")?, server.container());
    let socket = folder.path().join("docker.sock");
    let engine = container.docker.host().local_socket().ok_or("Docker has no local socket")?;
    let _commands = wire::http(&socket, engine, point, move |method, uri| is_effect(method.as_str(), uri.path()))?;
    let docker = Docker::connect(Host::socket(&socket))?;
    Ok(point.run(Box::pin(change(Container { docker: &docker, ..container }.server(**server)))).await)
}

// --- [TESTS] ---------------------------------------------------------------------------

// --- [ONE_DATABASE]

#[tokio::test]
async fn one_database_returns_from_before_the_drop_and_nothing_is_left_of_the_recovery() -> Result<(), Box<dyn Error>> {
    let shop = Shop::new().await?;
    let (server, recovery, (caller, registration)) = (shop.own.server(), shop.recovery(shop.before_drop).await?, AbortHandle::new_pair());
    let container = server.container();
    let waiting = async |_: IsolatedServer<'_>, _: RecoveryEnd| {
        caller.abort();
        pending::<Result<(), PostgresError>>().await
    };
    let cancelled = Abortable::new(Box::pin(container.with_recovered(&shop.archiving, &recovery, None, waiting)), registration).await;
    assert_matches!(cancelled, Err(Aborted));
    shop.own.docker.finished().await;
    assert_eq!(shop.folders()?, [format!("{DATA}/docker")], "after its caller was cancelled");

    let origin = async |isolated: IsolatedServer<'_>, _: RecoveryEnd| isolated.read::<String>("large", "SELECT to_jsonb(name) FROM origin").await;
    let renamed = Box::pin(container.with_recovered(&shop.archiving, &recovery, Some("large"), &origin)).await?;
    assert_eq!(renamed, ["staged"], "a database that had another name when the base backup was taken");
    assert_matches!(Box::pin(container.with_recovered(&shop.archiving, &recovery, Some("staged"), &origin)).await, Err(PostgresError::Refused { .. }), "a name nothing had by then");

    let restoration = Restoration::of(&server, "shop").await?;
    let staged = Box::pin(restoration.stage_recovered(&server, &shop.archiving, &recovery, None)).await?;
    let end = staged.stage.copy.recovered.ok_or("the copy does not say how far it was recovered")?;
    assert_eq!((staged.stage.copy.verified.rows, end.reached, shop.rows().await?), (38, Reached::Target, None), "rows then, and in the database that serves");
    assert_eq!(Box::pin(restoration.stage_recovered(&server, &shop.archiving, &recovery, None)).await?, staged, "a repeat");
    staged.install(&server).await?.reopen(&server).await?;
    let mut small = shop.own.login(shop.own.ports[0], "postgres", "small").await?;
    let beside = sqlx::query_scalar::<_, i64>("SELECT count(*) FROM measure").fetch_one(&mut small).await?;
    assert_eq!((shop.rows().await?, beside, shop.folders()?), (Some(38), 100_000, vec![format!("{DATA}/docker")]), "rows of both databases, and folders");
    Ok(())
}

#[tokio::test]
async fn a_store_that_fails_during_the_replay_ends_the_recovery_and_shortens_nothing() -> Result<(), Box<dyn Error>> {
    let shop = Shop::new().await?;
    let (server, unit) = (shop.own.server(), shop.own.container());
    shop.recovery(shop.after_drop).await?;
    let newest = Target::Newest.resolve(&server.archive(&shop.archiving.stanza, &Archive::default()).await?)?;
    let noted = async |isolated: IsolatedServer<'_>, _: RecoveryEnd| has_note(isolated).await;
    let pause = Pause::before(1);
    let uploads = |method: &str, _: &str| method == "PUT";
    let point = Arc::clone(&pause.point);
    let mut recovering = pin!(through(&server, &point, uploads, async |server| server.container().with_recovered(&shop.archiving, &newest, None, &noted).await));
    let paused = pause.during(&mut recovering).await.map_err(|ended| ended.to_string())?;
    let consumers = docker(&["ps", "--filter", &format!("volume={unit}"), "--format", "{{.Names}}"], "")?;
    let isolated = consumers.lines().find(|name| *name != unit).ok_or("no isolated server runs")?;
    docker(&["exec", isolated, "truncate", "--size=0", "/etc/pgbackrest/pgbackrest.conf"], "")?;
    paused.resume();
    assert_matches!(recovering.await?, Some(Err(PostgresError::Docker(_))), "without an archive to read from");
    assert_eq!(shop.folders()?, [format!("{DATA}/docker")], "after the store failed");
    assert_eq!(Box::pin(server.container().with_recovered(&shop.archiving, &newest, None, &noted)).await?, [false], "with the archive back");
    Ok(())
}

// --- [WHOLE_SERVER]

#[tokio::test]
async fn a_server_goes_on_from_an_instant_and_can_return_to_what_it_replaced() -> Result<(), Box<dyn Error>> {
    let shop = Shop::new().await?;
    let (server, recovery, image, lock) = (shop.own.server(), shop.recovery(shop.before_drop).await?, image("postgres")?, shop.lock()?);
    let (configuration, logins) = (shop.own.configuration(&BTreeMap::new()), shop.logins(&["writer"]));
    let recovered = Box::pin(Successor::of(&server, recovery.clone()).await?.stage(&server, &shop.archiving)).await?;
    assert_eq!(Box::pin(recovered.with_recovered(&server, has_note)).await?, [true], "what would serve");
    assert_eq!(server.successors(&image).await?, [SuccessorStage::Recovered(recovered.clone())]);
    let mut administrator = shop.own.login(shop.own.ports[0], "postgres", "postgres").await?;
    sqlx::raw_sql("ALTER SYSTEM SET archive_command = 'false'").execute(&mut administrator).await?;
    sqlx::raw_sql("SELECT pg_reload_conf(), pg_sleep(0.5)").execute(&mut administrator).await?;
    let unsent = sqlx::query_scalar::<_, String>("SELECT pg_walfile_name(pg_switch_wal())").fetch_one(&mut administrator).await?;
    let ready = Box::pin(recovered.prepare(&server, &shop.archiving, &logins, UnarchivedWal::Refuse)).await?;
    assert_eq!(ready.stage.logins.passwordless.iter().collect::<Vec<_>>(), ["retired"], "logins nobody knows a password of");
    ready.undo(&server).await?;
    assert!(!server.push_missing_wal(&shop.archiving.stanza).await?.contains(&unsent), "{unsent}, which its server could not archive");
    execute(&shop.own, "postgres", &["ALTER SYSTEM RESET archive_command", "SELECT pg_reload_conf()"]).await?;
    assert_eq!((shop.rows().await?, shop.folders()?, server.successors(&image).await?), (None, vec![format!("{DATA}/docker")], vec![]), "after it was undone");

    let successor = Successor::of(&server, recovery).await?;
    let serving = Box::pin(successor.run(&server, &configuration, &logins, &lock)).await?;
    assert_eq!(Box::pin(successor.run(&server, &configuration, &logins, &lock)).await?, serving, "a repeat");
    let refused = async |role: &str, password: &str| Ok::<_, sqlx::Error>(sqlstate(login(shop.own.ports[0], role, &password.into(), "shop").await)?.is_some());
    let logins_refused = [refused("writer", "current").await?, refused("writer", "former").await?, refused("visitor", "changed").await?, refused("retired", "former").await?];
    assert_eq!((serving.stage.end.timeline, serving.stage.end.reached, shop.rows().await?), (2, Reached::Target, Some(38)));
    assert_eq!(logins_refused, [false, true, false, true], "whether a login is refused");
    assert_matches!(successor.undo(&server).await, Err(PostgresError::Refused { .. }));

    let (first, former) = (serving.directory(), format!("{DATA}/docker"));
    let single = ["exec", &shop.own.container(), "gosu", "postgres", "postgres", "--single", "-D", &former, "postgres"].map(str::to_owned);
    let restarted = docker(&single.each_ref().map(String::as_str), "");
    assert!(restarted.is_err(), "a server on the former data: {restarted:?}");
    let installed = shop.server_in(&first);
    let left = Box::pin(serving.with_former(&server, has_note)).await?;
    let back = shop.recovery(shop.after_drop).await?;
    let led = Box::pin(installed.container().with_recovered(&shop.archiving, &back, None, async |isolated, _| has_note(isolated).await)).await?;
    assert_eq!((left, led), (vec![false], vec![false]), "whether the table is in the former data, and in what the former timeline leads to");

    let next = Box::pin(Successor::of(&installed, back).await?.run(&installed, &configuration, &logins, &lock)).await?;
    assert_eq!((next.stage.end.timeline, shop.rows().await?, server.successors(&image).await?.len()), (3, None, 2), "after a second recovery");
    for _ in 0..2 {
        serving.forget(&server).await?;
        next.forget(&installed).await?;
    }
    assert_eq!((shop.folders()?, server.successors(&image).await?), (vec![next.directory()], vec![]), "without former data");
    Ok(())
}

#[tokio::test]
async fn a_server_that_died_and_one_that_is_gone_come_back_from_the_archive() -> Result<(), Box<dyn Error>> {
    let shop = Shop::new().await?;
    let (server, recovery, unit, lock) = (shop.own.server(), shop.recovery(shop.before_drop).await?, shop.own.container(), shop.lock()?);
    let (configuration, logins) = (shop.own.configuration(&BTreeMap::new()), shop.logins(&["writer"]));
    let recovered = Box::pin(Successor::of(&server, recovery.clone()).await?.stage(&server, &shop.archiving)).await?;
    docker(&["kill", &unit], "")?;
    let refused = Box::pin(recovered.prepare(&server, &shop.archiving, &logins, UnarchivedWal::Refuse)).await;
    assert_matches!(refused, Err(PostgresError::Refused { .. }), "while the end of its WAL is on its disk alone");
    let ready = Box::pin(recovered.prepare(&server, &shop.archiving, &logins, UnarchivedWal::Abandon)).await?;
    assert_eq!(ready.stage.logins.passwordless.iter().collect::<Vec<_>>(), ["retired", "visitor"], "logins only the dead server knew");
    ready.undo(&server).await?;
    assert_eq!(docker(&["inspect", "--format", "{{.State.Running}}", &unit], "")?, "false", "a server that was dead before");

    docker(&["rm", "--force", &unit], "")?;
    docker(&["volume", "rm", &unit], "")?;
    let (image, network) = (image("postgres")?, shop.own.project.network().name);
    let client = ArchiveClient { docker: &shop.own.docker, namespace: &shop.own.project.namespace, image: &image, archiving: &shop.archiving, network_mode: Some(&network) };
    let recovery = Target::Instant { at: shop.before_drop, timeline: None }.resolve(&client.archive(&Archive::default()).await?)?;
    let serving = Box::pin(Successor::of(&server, recovery).await?.run(&server, &configuration, &logins, &lock)).await?;
    assert_eq!((shop.rows().await?, shop.folders()?), (Some(38), vec![serving.directory()]));
    Ok(())
}

#[rstest]
#[tokio::test]
async fn an_exchange_of_servers_cut_before_inside_or_after_it_leaves_one_of_both_whole(
    #[values(Moment::Prepared, Moment::Exchanging, Moment::Installed)] cut: Moment,
    #[values(Fault::LostReply, Fault::CrashAfter)] fault: Fault,
) -> Result<(), Box<dyn Error>> {
    let shop = Shop::new().await?;
    let (server, logins, configuration) = (shop.own.server(), shop.logins(&[]), shop.own.configuration(&BTreeMap::new()));
    let successor = Successor::of(&server, shop.recovery(shop.before_drop).await?).await?;
    let recovered = Box::pin(successor.stage(&server, &shop.archiving)).await?;
    let (moment, reached) = watch::channel(None);
    let exchanging = async |server: Instance<'_>| {
        let ready = recovered.prepare(&server, &shop.archiving, &logins, UnarchivedWal::Refuse).await?;
        _ = moment.send_replace(Some(Moment::Prepared));
        let run = async |next: &Instance<'_>| {
            _ = moment.send_replace(Some(Moment::Exchanging));
            let ran = next.run(&configuration).await.map(drop);
            _ = moment.send_replace(Some(Moment::Installed));
            ran
        };
        ready.install(&server, run).await
    };
    let point = fault.at(0);
    let ended = through(&server, &point, move |method, path| *reached.borrow() == Some(cut) && cut.shows_in(method, path), exchanging).await?;
    assert!(point.is_reached(), "nothing was cut: {ended:?}");

    match OptionFuture::from((fault == Fault::LostReply).then(|| recovered.undo(&server))).await {
        Some(Ok(())) => {
            assert_eq!((shop.rows().await?, shop.folders()?), (None, vec![format!("{DATA}/docker")]), "undone after {ended:?}");
            return Ok(());
        }
        Some(Err(PostgresError::Refused { .. })) => assert_eq!(shop.rows().await?, Some(38), "undo refused after {ended:?}"),
        Some(Err(other)) => return Err(other.into()),
        None => (),
    }
    let ready = Box::pin(recovered.prepare(&server, &shop.archiving, &logins, UnarchivedWal::Refuse)).await?;
    let installed = Box::pin(ready.install(&server, async |next: &Instance<'_>| next.run(&configuration).await.map(drop))).await?;
    assert_eq!(shop.rows().await?, Some(38), "rows of the instant, after its repeat");
    installed.forget(&server).await?;
    assert_eq!(shop.folders()?, [installed.directory()], "folders without former data");
    Ok(())
}
