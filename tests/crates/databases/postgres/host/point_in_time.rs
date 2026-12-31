use core::{assert_matches, error::Error, future::pending, pin::pin, time::Duration};
use std::{io, sync::Arc};

use futures::future::{AbortHandle, Abortable, Aborted, OptionFuture};
use jiff::Timestamp;
use rstest::rstest;
use secrecy::SecretString;
use tempfile::TempDir;
use tokio::sync::watch;
use tokio::time::sleep;
use zirbana_docker_tests::{Service, docker};
use zirbana_faults::{Failpoint, Fault, Pause};
use zirbana_postgres::PostgresError;
use zirbana_postgres::docker::{ArchiveClient, Container, Instance, IsolatedServer, Reached, RecoveryEnd, Restoration, Successor, SuccessorStage, UnarchivedWal};
use zirbana_postgres::installation::ADMINISTRATOR;
use zirbana_postgres::pgbackrest::{Archive, Archiving, BackupKind, LocalLock, Recovery, Segment, Target, Unrecoverable};
use zirbana_postgres::replication::Position;
use zirbana_postgres::roles::{Login, ValidLogins};
use zirbana_postgres_tests::{OwnServer, archive_in, eventually, image, login, sqlstate};

use super::intercepted;

// --- [VALUES] --------------------------------------------------------------------------

const FORMER: &str = "/var/lib/postgresql/19/docker";

const NOW: &str = "SELECT to_json(clock_timestamp()) #>> '{}'";

// --- [TYPES] ---------------------------------------------------------------------------

struct Shop {
    own: OwnServer,
    archiving: Archiving,
    locks: TempDir,
    current: SecretString,
    before_drop: Timestamp,
    drop: Position,
    after_drop: Timestamp,
}

impl Shop {
    async fn new() -> Result<Self, Box<dyn Error>> {
        const POSITION: &str = "SELECT concat_ws('-', system_identifier, timeline_id, pg_current_wal_insert_lsn()) FROM pg_control_system(), pg_control_checkpoint()";
        let (store, archiving) = archive_in(Service::rustfs, Duration::from_secs(2))?;
        let (own, locks) = (OwnServer::archived(&store, &archiving).await?, tempfile::tempdir()?);
        own.execute("postgres", &["CREATE ROLE writer LOGIN PASSWORD 'former'; CREATE ROLE visitor LOGIN PASSWORD 'former'; CREATE ROLE retired LOGIN PASSWORD 'former'"]).await?;
        own.execute("postgres", &["CREATE DATABASE shop OWNER writer", "CREATE DATABASE large", "CREATE DATABASE staged"]).await?;
        own.execute("large", &["CREATE TABLE measure AS SELECT generate_series(1, 100000) AS id"]).await?;
        own.execute("staged", &["CREATE TABLE origin AS SELECT 'staged'::text AS name"]).await?;
        own.execute("shop", &["CREATE TABLE note (id int PRIMARY KEY, text text); INSERT INTO note SELECT id, 'kept' FROM generate_series(1, 37) id; ALTER TABLE note OWNER TO writer"]).await?;
        let lock = LocalLock::acquire(locks.path(), archiving.stanza.clone())?;
        own.server().back_up(&archiving, &lock, Some(BackupKind::Full)).await?.ok_or("the server took no base backup")?;
        lock.release()?;
        sleep(Duration::from_millis(1100)).await;
        own.execute("postgres", &["ALTER DATABASE large RENAME TO small", "ALTER DATABASE staged RENAME TO large"]).await?;
        own.execute("shop", &["INSERT INTO note VALUES (38, 'after the backup')"]).await?;
        let (before_drop, drop) = (own.value::<String>("shop", NOW).await?.parse()?, own.value::<String>("shop", POSITION).await?.parse()?);
        own.execute("shop", &["DROP TABLE note", "ALTER ROLE visitor PASSWORD 'changed'", "DROP ROLE retired"]).await?;
        let after_drop = own.value::<String>("shop", NOW).await?.parse()?;
        own.execute("postgres", &["CREATE TABLE later ()"]).await?;
        Ok(Self { own, archiving, locks, current: "current".into(), before_drop, drop, after_drop })
    }

    fn logins(&self, roles: &[&'static str]) -> ValidLogins<'_> {
        let roles = roles.iter().map(|&user| Login { user, password: &self.current }).collect();
        ValidLogins { administrator: Login { user: ADMINISTRATOR, password: &self.own.password }, roles, .. }
    }

    fn lock(&self) -> io::Result<LocalLock> { LocalLock::acquire(self.locks.path(), self.archiving.stanza.clone()) }

    async fn recovery(&self, target: Target) -> Result<Recovery, Box<dyn Error>> {
        let server = self.own.server();
        eventually(async || match target.resolve(&server.archive(&self.archiving.stanza, &Archive::default()).await?) {
            Err(outside @ Unrecoverable::Outside { .. }) => Ok(Err(outside)),
            resolved => Ok(Ok(resolved?)),
        })
        .await
    }

    async fn rows(&self) -> Result<Option<i64>, sqlx::Error> {
        match self.own.value("shop", "SELECT count(*) FROM note").await {
            Err(sqlx::Error::Database(answer)) if answer.code().as_deref() == Some("42P01") => Ok(None),
            rows => rows.map(Some),
        }
    }

    fn folders(&self) -> io::Result<Vec<String>> {
        let listed = docker(&["exec", &self.own.container(), "find", "/var/lib/postgresql/19", "-mindepth", "1", "-maxdepth", "1", "-type", "d"], "")?;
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

const fn at(at: Timestamp) -> Target { Target::Instant { at, timeline: None } }

async fn has_note(isolated: IsolatedServer<'_>) -> Result<Vec<bool>, PostgresError> { isolated.read("shop", "SELECT to_jsonb(to_regclass('note') IS NOT NULL)").await }

async fn through<T>(
    server: &Instance<'_>,
    point: &Arc<Failpoint>,
    is_effect: impl Fn(&str, &str) -> bool + Clone + Send + Sync + 'static,
    change: impl AsyncFnOnce(Instance<'_>) -> Result<T, PostgresError>,
) -> Result<Option<Result<T, PostgresError>>, Box<dyn Error>> {
    let container = server.container();
    let (docker, _commands) = intercepted(container.docker, point, is_effect)?;
    Ok(point.run(Box::pin(change(Container { docker: &docker, ..container }.server(**server)))).await)
}

// --- [TESTS] ---------------------------------------------------------------------------

#[tokio::test]
async fn one_database_returns_from_before_the_drop_and_no_recovery_leaves_anything() -> Result<(), Box<dyn Error>> {
    let shop = Shop::new().await?;
    let (server, unit, recovery) = (shop.own.server(), shop.own.container(), shop.recovery(at(shop.before_drop)).await?);
    let (container, (caller, registration)) = (server.container(), AbortHandle::new_pair());
    let waiting = async |_: IsolatedServer<'_>, _: RecoveryEnd| {
        caller.abort();
        pending::<Result<(), PostgresError>>().await
    };
    assert_matches!(Abortable::new(Box::pin(container.with_recovered(&shop.archiving, &recovery, None, waiting)), registration).await, Err(Aborted));
    shop.own.docker.finished().await;
    assert_eq!(shop.folders()?, [FORMER], "after its caller was cancelled");

    shop.recovery(at(shop.after_drop)).await?;
    let (newest, pause) = (shop.recovery(Target::Newest).await?, Pause::before(1));
    let noted = async |isolated: IsolatedServer<'_>, _: RecoveryEnd| has_note(isolated).await;
    let point = Arc::clone(&pause.point);
    let mut recovering = pin!(through(&server, &point, |method, _| method == "PUT", async |server| server.container().with_recovered(&shop.archiving, &newest, None, &noted).await));
    let paused = pause.during(&mut recovering).await.map_err(|ended| ended.to_string())?;
    let consumers = docker(&["ps", "--filter", &format!("volume={unit}"), "--format", "{{.Names}}"], "")?;
    let isolated = consumers.lines().find(|name| *name != unit).ok_or("no isolated server runs")?;
    docker(&["exec", isolated, "truncate", "--size=0", "/etc/pgbackrest/pgbackrest.conf"], "")?;
    paused.resume();
    assert_matches!(recovering.await?, Some(Err(PostgresError::Docker(_))), "without an archive to read from, a replay ends and shortens nothing");
    assert_eq!(shop.folders()?, [FORMER], "after the store failed");
    assert_eq!(Box::pin(container.with_recovered(&shop.archiving, &newest, None, &noted)).await?, [false], "with the archive back");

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
    let beside = shop.own.value::<i64>("small", "SELECT count(*) FROM measure").await?;
    assert_eq!((shop.rows().await?, beside, shop.folders()?), (Some(38), 100_000, vec![FORMER.to_owned()]), "rows of both databases, and folders");
    Ok(())
}

// --- [WHOLE_SERVER]

#[tokio::test]
async fn a_server_goes_on_from_an_instant_and_can_return_to_what_it_replaced() -> Result<(), Box<dyn Error>> {
    let shop = Shop::new().await?;
    let (server, recovery, image, lock) = (shop.own.server(), shop.recovery(at(shop.before_drop)).await?, image("postgres")?, shop.lock()?);
    let (configuration, logins) = (&shop.own.configuration, shop.logins(&["writer"]));
    let planned = Successor::of(&server, shop.recovery(at(shop.after_drop)).await?).await?;
    let recovered = Box::pin(planned.along(recovery.clone()).stage(&server, &shop.archiving)).await?;
    assert_eq!(Box::pin(planned.stage(&server, &shop.archiving)).await?, recovered, "a repeat on the value whose recovery gave way to another");
    assert_eq!(Box::pin(recovered.with_recovered(&server, has_note)).await?, [true], "what would serve");
    assert_eq!(server.successors(&image).await?, [SuccessorStage::Recovered(recovered.clone())]);
    shop.own.execute("postgres", &["ALTER SYSTEM SET archive_command = 'false'", "SELECT pg_reload_conf(), pg_sleep(0.5)"]).await?;
    let unsent = shop.own.value::<String>("postgres", "SELECT pg_walfile_name(pg_switch_wal())").await?;
    let ready = Box::pin(recovered.prepare(&server, &shop.archiving, &logins, UnarchivedWal::Refuse)).await?;
    assert_eq!(ready.stage.logins.passwordless, ["retired".to_owned()].into(), "logins nobody knows a password of");
    ready.undo(&server).await?;
    let (sent, unsent) = (server.archive(&shop.archiving.stanza, &Archive::default()).await?, unsent.parse::<Segment>()?);
    let mut sent = sent.clusters.iter().filter_map(|cluster| cluster.timelines.get(&unsent.timeline)).flat_map(|timeline| &timeline.wal);
    assert!(sent.any(|wal| wal.contains(&unsent.number)), "{unsent}, which its server could not archive");
    shop.own.execute("postgres", &["ALTER SYSTEM RESET archive_command", "SELECT pg_reload_conf()"]).await?;
    assert_eq!((shop.rows().await?, shop.folders()?, server.successors(&image).await?), (None, vec![FORMER.to_owned()], vec![]), "after it was undone");

    let successor = Successor::of(&server, recovery).await?;
    let serving = Box::pin(successor.run(&server, configuration, &logins, &lock)).await?;
    assert_eq!(Box::pin(successor.run(&server, configuration, &logins, &lock)).await?, serving, "a repeat");
    assert_eq!((serving.stage.end.timeline, serving.stage.end.reached, shop.rows().await?), (2, Reached::Target, Some(38)));
    for (role, password, is_refused) in [("writer", "current", false), ("writer", "former", true), ("visitor", "changed", false), ("retired", "former", true)] {
        assert_eq!(sqlstate(login(shop.own.ports[0], role, &password.into(), "shop").await)?.is_some(), is_refused, "whether {role} is refused with its {password} password");
    }
    assert_matches!(successor.undo(&server).await, Err(PostgresError::Refused { .. }));

    let first = serving.directory();
    let restarted = docker(&["exec", &shop.own.container(), "gosu", "postgres", "postgres", "--single", "-D", FORMER, "postgres"], "");
    assert!(restarted.is_err(), "a server on the former data: {restarted:?}");
    let installed = Container { data_directory: &first, ..server.container() }.server(*server);
    let left = Box::pin(serving.with_former(&server, has_note)).await?;
    let back = shop.recovery(at(shop.after_drop)).await?;
    let led = Box::pin(installed.container().with_recovered(&shop.archiving, &back, None, async |isolated, _| has_note(isolated).await)).await?;
    assert_eq!((left, led), (vec![false], vec![false]), "whether the table is in the former data, and in what the former timeline leads to");

    let next = Box::pin(Successor::of(&installed, back).await?.run(&installed, configuration, &logins, &lock)).await?;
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
    let (server, target, unit, lock) = (shop.own.server(), Target::Position(shop.drop), shop.own.container(), shop.lock()?);
    let (configuration, logins) = (&shop.own.configuration, shop.logins(&["writer"]));
    let recovered = Box::pin(Successor::of(&server, shop.recovery(target).await?).await?.stage(&server, &shop.archiving)).await?;
    docker(&["kill", &unit], "")?;
    let refused = Box::pin(recovered.prepare(&server, &shop.archiving, &logins, UnarchivedWal::Refuse)).await;
    assert_matches!(refused, Err(PostgresError::Refused { .. }), "while the end of its WAL is on its disk alone");
    let ready = Box::pin(recovered.prepare(&server, &shop.archiving, &logins, UnarchivedWal::Abandon)).await?;
    assert_eq!(ready.stage.logins.passwordless, ["retired", "visitor"].map(str::to_owned).into(), "logins only the dead server knew");
    ready.undo(&server).await?;
    assert_eq!(docker(&["inspect", "--format", "{{.State.Running}}", &unit], "")?, "false", "a server that was dead before");

    docker(&["rm", "--force", &unit], "")?;
    docker(&["volume", "rm", &unit], "")?;
    let (image, network) = (image("postgres")?, shop.own.docker.project.network().name);
    let client = ArchiveClient { docker: &shop.own.docker, image: &image, archiving: &shop.archiving, network_mode: Some(&network) };
    let recovery = target.resolve(&client.archive(&Archive::default()).await?)?;
    let serving = Box::pin(Successor::of(&server, recovery).await?.run(&server, configuration, &logins, &lock)).await?;
    assert_eq!((shop.rows().await?, shop.folders()?), (Some(38), vec![serving.directory()]), "rows before the position of the drop, and folders");
    Ok(())
}

#[rstest]
#[tokio::test]
async fn an_exchange_of_servers_cut_before_inside_or_after_it_leaves_one_of_both_whole(
    #[values(Moment::Prepared, Moment::Exchanging, Moment::Installed)] cut: Moment,
    #[values(Fault::LostReply, Fault::CrashAfter)] fault: Fault,
) -> Result<(), Box<dyn Error>> {
    let shop = Shop::new().await?;
    let (server, logins, configuration) = (shop.own.server(), shop.logins(&[]), &shop.own.configuration);
    let successor = Successor::of(&server, shop.recovery(at(shop.before_drop)).await?).await?;
    let recovered = Box::pin(successor.stage(&server, &shop.archiving)).await?;
    let (moment, reached) = watch::channel(None);
    let exchanging = async |server: Instance<'_>| {
        let ready = recovered.prepare(&server, &shop.archiving, &logins, UnarchivedWal::Refuse).await?;
        _ = moment.send_replace(Some(Moment::Prepared));
        let run = async |next: &Instance<'_>| {
            _ = moment.send_replace(Some(Moment::Exchanging));
            let ran = next.run(configuration).await.map(drop);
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
            assert_eq!((shop.rows().await?, shop.folders()?), (None, vec![FORMER.to_owned()]), "undone after {ended:?}");
            return Ok(());
        }
        Some(Err(PostgresError::Refused { .. })) => assert_eq!(shop.rows().await?, Some(38), "undo refused after {ended:?}"),
        Some(Err(other)) => return Err(other.into()),
        None => (),
    }
    let ready = Box::pin(recovered.prepare(&server, &shop.archiving, &logins, UnarchivedWal::Refuse)).await?;
    let installed = Box::pin(ready.install(&server, async |next: &Instance<'_>| next.run(configuration).await.map(drop))).await?;
    installed.forget(&server).await?;
    assert_eq!((shop.rows().await?, shop.folders()?), (Some(38), vec![installed.directory()]), "rows of the instant after its repeat, and folders without former data");
    Ok(())
}
