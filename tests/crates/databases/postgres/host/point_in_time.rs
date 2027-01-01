use core::{assert_matches, error::Error, future::pending, time::Duration};
use std::io;

use futures::future::{AbortHandle, Abortable, Aborted};
use jiff::Timestamp;
use rstest::rstest;
use secrecy::SecretString;
use tokio::sync::watch;
use tokio::time::sleep;
use zirbana_docker_tests::{Call, Service, docker, intercepted};
use zirbana_faults::{Fault, Pause};
use zirbana_postgres::PostgresError;
use zirbana_postgres::docker::{Container, Instance, IsolatedServer, Reached, RecoveredLogins, RecoveredServer, RecoveryEnd, Restoration, Successor, SuccessorProgress, UnarchivedWal};
use zirbana_postgres::installation::ADMINISTRATOR;
use zirbana_postgres::pgbackrest::{BackupKind, Recovery, Segment, Target, Unrecoverable};
use zirbana_postgres::replication::Position;
use zirbana_postgres::roles::{Login, ValidLogin, ValidLogins};
use zirbana_postgres_tests::{eventually, image, login, sqlstate};

use super::archiving::Archived;

// --- [VALUES] --------------------------------------------------------------------------

const FORMER: &str = "/var/lib/postgresql/19/docker";

// --- [TYPES] ---------------------------------------------------------------------------

struct Shop {
    archived: Archived,
    current: SecretString,
    before_drop: Timestamp,
    drop: Position,
    after_drop: Timestamp,
}

impl Shop {
    async fn new() -> Result<Self, Box<dyn Error>> {
        const NOW: &str = "SELECT to_json(clock_timestamp()) #>> '{}'";
        const POSITION: &str = "SELECT concat_ws('-', system_identifier, timeline_id, pg_current_wal_insert_lsn()) FROM pg_control_system(), pg_control_checkpoint()";
        const ROLES: &str = "CREATE ROLE writer LOGIN PASSWORD 'former'; CREATE ROLE visitor LOGIN PASSWORD 'former'; CREATE ROLE retired LOGIN PASSWORD 'former'";
        let archived = Archived::new(Service::rustfs, Duration::from_secs(1)).await?;
        let own = &archived.own;
        own.execute("postgres", &[ROLES, "CREATE DATABASE shop OWNER writer", "CREATE DATABASE large", "CREATE DATABASE staged"]).await?;
        own.execute("large", &["CREATE TABLE measure AS SELECT generate_series(1, 100000) AS id"]).await?;
        own.execute("staged", &["CREATE TABLE origin AS SELECT 'staged'::text AS name"]).await?;
        own.execute("shop", &["CREATE TABLE note (id int PRIMARY KEY, text text); INSERT INTO note SELECT id, 'kept' FROM generate_series(1, 37) id; ALTER TABLE note OWNER TO writer"]).await?;
        archived.back_up(Some(BackupKind::Full)).await?;
        sleep(Duration::from_millis(1100)).await;
        own.execute("postgres", &["ALTER DATABASE large RENAME TO small", "ALTER DATABASE staged RENAME TO large"]).await?;
        own.execute("shop", &["INSERT INTO note VALUES (38, 'after the backup')"]).await?;
        let (before_drop, drop) = (own.value::<String>("shop", NOW).await?.parse()?, own.value::<String>("shop", POSITION).await?.parse()?);
        own.execute("shop", &["DROP TABLE note", "ALTER ROLE visitor PASSWORD 'changed'", "DROP ROLE retired"]).await?;
        let after_drop = own.value::<String>("shop", NOW).await?.parse()?;
        own.execute("postgres", &["CREATE TABLE later ()"]).await?;
        Ok(Self { archived, current: "current".into(), before_drop, drop, after_drop })
    }

    async fn recovery(&self, target: Target) -> Result<Recovery, Box<dyn Error>> {
        eventually(async || match target.resolve(&self.archived.archive().await?) {
            Err(outside @ Unrecoverable::Outside { .. }) => Ok(Err(outside)),
            resolved => Ok(Ok(resolved?)),
        })
        .await
    }

    // --- [SUCCESSOR]

    fn logins(&self) -> ValidLogins<'_> {
        ValidLogins {
            administrator: Login { user: ADMINISTRATOR, password: &self.archived.own.password },
            logins: vec![ValidLogin { login: Login { user: "writer", password: &self.current }, .. }],
            ..
        }
    }

    async fn prepare(&self, server: &Instance<'_>, successor: &Successor, unarchived: UnarchivedWal) -> Result<RecoveredServer, PostgresError> {
        Box::pin(successor.prepare(server, &self.archived.archiving, &self.logins(), unarchived)).await
    }

    async fn install(&self, server: &Instance<'_>, successor: &Successor) -> Result<(), PostgresError> {
        Box::pin(successor.install(server, async |next: &Instance<'_>| next.run(&self.archived.own.configuration).await.map(drop))).await
    }

    async fn run(&self, server: &Instance<'_>, successor: &Successor) -> Result<RecoveredServer, PostgresError> {
        Box::pin(successor.run(server, &self.archived.own.configuration, &self.logins(), &self.archived.lock()?)).await
    }

    // --- [CONTENTS]

    async fn rows(&self) -> Result<Option<i64>, sqlx::Error> {
        match self.archived.own.value("shop", "SELECT count(*) FROM note").await {
            Err(sqlx::Error::Database(answer)) if answer.code().as_deref() == Some("42P01") => Ok(None),
            rows => rows.map(Some),
        }
    }

    fn folders(&self) -> io::Result<Vec<String>> {
        let listed = docker(&["exec", &self.archived.own.container(), "find", "/var/lib/postgresql/19", "-mindepth", "1", "-maxdepth", "1", "-type", "d"], "")?;
        Ok(listed.lines().map(str::to_owned).collect())
    }
}

// --- [OPERATIONS] ----------------------------------------------------------------------

async fn has_note(isolated: IsolatedServer<'_>) -> Result<Vec<bool>, PostgresError> { isolated.read("shop", "SELECT to_jsonb(to_regclass('note') IS NOT NULL)").await }

// --- [FIXTURES] ------------------------------------------------------------------------

const fn at(at: Timestamp) -> Target { Target::Instant { at, timeline: None } }

// --- [TESTS] ---------------------------------------------------------------------------

// --- [DATABASES]

#[tokio::test]
async fn databases_return_from_before_the_drop_and_no_recovery_leaves_anything() -> Result<(), Box<dyn Error>> {
    let shop = Shop::new().await?;
    let Archived { own, archiving, .. } = &shop.archived;
    let (server, unit, recovery) = (own.server(), own.container(), shop.recovery(at(shop.before_drop)).await?);
    let (container, (caller, registration)) = (server.container(), AbortHandle::new_pair());
    let waiting = async |_: IsolatedServer<'_>, _: RecoveryEnd| {
        caller.abort();
        pending::<Result<(), PostgresError>>().await
    };
    assert_matches!(Abortable::new(Box::pin(container.with_recovered(archiving, &recovery, &[], waiting)), registration).await, Err(Aborted));
    own.docker.finished().await;
    assert_eq!(shop.folders()?, [FORMER], "after its caller was cancelled");

    shop.recovery(at(shop.after_drop)).await?;
    let (newest, pause) = (shop.recovery(Target::Newest).await?, Pause::before(1));
    let noted = async |isolated: IsolatedServer<'_>, _: RecoveryEnd| has_note(isolated).await;
    let (watched, _commands) = intercepted(container.docker, &pause.point, Call::is_upload)?;
    let watched = Container { docker: &watched, ..container };
    let mut recovering = Box::pin(watched.with_recovered(archiving, &newest, &[], &noted));
    let paused = pause.during(&mut recovering).await.map_err(|ended| ended.to_string())?;
    let consumers = docker(&["ps", "--filter", &format!("volume={unit}"), "--format", "{{.Names}}"], "")?;
    let isolated = consumers.lines().find(|name| *name != unit).ok_or("no isolated server runs")?;
    docker(&["exec", isolated, "truncate", "--size=0", "/etc/pgbackrest/pgbackrest.conf"], "")?;
    paused.resume();
    assert_matches!(recovering.await, Err(PostgresError::Docker(_)), "without an archive to read from, a replay ends and shortens nothing");
    assert_eq!(shop.folders()?, [FORMER], "after the store failed");
    assert_eq!(Box::pin(container.with_recovered(archiving, &newest, &[], &noted)).await?, [false], "with the archive back");

    let origin = async |isolated: IsolatedServer<'_>, _: RecoveryEnd| isolated.read::<String>("large", "SELECT to_jsonb(name) FROM origin").await;
    let renamed = Box::pin(container.with_recovered(archiving, &recovery, &["large"], &origin)).await?;
    assert_eq!(renamed, ["staged"], "a database that had another name when the base backup was taken");
    assert_matches!(Box::pin(container.with_recovered(archiving, &recovery, &["staged"], &origin)).await, Err(PostgresError::Refused { .. }), "a name nothing had by then");

    let [notes, measures] = [Restoration::of(&server, "shop").await?, Restoration::of(&server, "small").await?];
    let copies = Box::pin(server.stage_recovered(&[&notes, &measures], archiving, &recovery, None)).await?;
    let [staged, beside] = copies.as_slice() else { return Err(format!("{} copies of two databases", copies.len()).into()) };
    let end = staged.recovered.ok_or("the copy does not say how far it was recovered")?;
    assert_eq!(
        (staged.verified.rows, beside.verified.rows, end.reached, shop.rows().await?),
        (38, 100_000, Reached::Target, None),
        "rows of two copies from one replay, and in the database that serves"
    );
    assert_eq!(Box::pin(server.stage_recovered(&[&notes, &measures], archiving, &recovery, None)).await?, copies, "a repeat");
    notes.install(&server).await?;
    notes.reopen(&server).await?;
    measures.undo(&server).await?;
    assert_eq!((shop.rows().await?, shop.folders()?), (Some(38), vec![FORMER.to_owned()]), "rows of the database that returned, and folders");
    Ok(())
}

// --- [WHOLE_SERVER]

#[tokio::test]
async fn a_server_goes_on_from_an_instant_and_can_return_to_what_it_replaced() -> Result<(), Box<dyn Error>> {
    let shop = Shop::new().await?;
    let Archived { own, archiving, .. } = &shop.archived;
    let (server, image, unit) = (own.server(), image("postgres")?, own.container());
    let progress = async || Ok::<_, PostgresError>(server.successors(&image).await?.into_iter().map(|record| (record.successor, record.progress)).collect::<Vec<_>>());
    let successor = Successor::of(&server, shop.recovery(at(shop.before_drop)).await?).await?;
    let end = Box::pin(successor.stage(&server, archiving)).await?;
    assert_eq!(Box::pin(successor.stage(&server, archiving)).await?, end, "a repeat");
    assert_eq!(Box::pin(successor.with_recovered(&server, has_note)).await?, [true], "what would serve");
    assert_eq!(progress().await?, [(successor.clone(), SuccessorProgress::Recovered { end, logins: None })]);
    own.execute("postgres", &["ALTER SYSTEM SET archive_command = 'false'", "SELECT pg_reload_conf(), pg_sleep(0.5)"]).await?;
    let unsent = own.value::<String>("postgres", "SELECT pg_walfile_name(pg_switch_wal())").await?.parse::<Segment>()?;
    let ready = shop.prepare(&server, &successor, UnarchivedWal::Refuse).await?;
    assert_eq!(ready.logins.passwordless, ["retired".to_owned()].into(), "logins nobody knows a password of");
    assert_eq!(progress().await?, [(successor.clone(), SuccessorProgress::Ready(ready.clone()))]);

    let started = async || {
        docker(&["start", &unit], "")?;
        eventually(async || Ok(shop.rows().await.map_err(|starting| starting.to_string()))).await
    };
    let prepared_again = async |moment: &str, logins: Option<RecoveredLogins>| {
        let installing = successor.install(&server, async |_: &Instance<'_>| Ok::<_, PostgresError>(())).await;
        assert_matches!(installing, Err(PostgresError::Refused { .. }), "what the former server wrote would be lost, {moment}");
        assert_eq!(progress().await?, [(successor.clone(), SuccessorProgress::Recovered { end, logins })], "{moment}");
        Ok::<_, Box<dyn Error>>(shop.prepare(&server, &successor, UnarchivedWal::Refuse).await?)
    };
    assert_eq!(started().await?, None, "the former server still lacks the table");
    let sent = shop.archived.archive().await?;
    let mut sent = sent.clusters.iter().filter_map(|cluster| cluster.timelines.get(&unsent.timeline)).flat_map(|timeline| &timeline.wal);
    assert!(sent.any(|wal| wal.contains(&unsent.number)), "{unsent}, which its server could not archive");
    own.execute("postgres", &["ALTER SYSTEM RESET archive_command", "SELECT pg_reload_conf()"]).await?;
    docker(&["stop", &unit], "")?;
    assert_eq!(prepared_again("as somebody started it and stopped it again", Some(ready.logins.clone())).await?, ready);
    started().await?;
    assert_eq!(prepared_again("as somebody started it", None).await?, ready);

    for run in ["first", "second"] {
        assert_eq!(shop.run(&server, &successor).await?, ready, "{run} run");
    }
    assert_eq!((ready.end.timeline, ready.end.reached, shop.rows().await?), (2, Reached::Target, Some(38)));
    for (role, password, is_refused) in [("writer", "current", false), ("writer", "former", true), ("visitor", "changed", false), ("retired", "former", true)] {
        assert_eq!(sqlstate(login(own.port, role, &password.into(), "shop").await)?.is_some(), is_refused, "whether {role} is refused with its {password} password");
    }
    assert_matches!(successor.undo(&server).await, Err(PostgresError::Refused { .. }));
    let restarted = docker(&["exec", &unit, "gosu", "postgres", "postgres", "--single", "-D", FORMER, "postgres"], "");
    assert!(restarted.is_err(), "a server on the former data: {restarted:?}");
    assert_eq!(Box::pin(successor.with_former(&server, has_note)).await?, [false], "whether the table is in the former data");

    let directory = successor.directory();
    let installed = Container { data_directory: &directory, ..server.container() }.server(*server);
    let next = Successor::of(&installed, shop.recovery(at(shop.after_drop)).await?).await?;
    let returned = shop.run(&installed, &next).await?;
    assert_eq!((returned.end.timeline, shop.rows().await?, server.successors(&image).await?.len()), (3, None, 2), "after a return to an instant that the former timeline alone has");
    for _ in 0..2 {
        successor.forget(&server).await?;
        next.forget(&installed).await?;
    }
    assert_eq!((shop.folders()?, server.successors(&image).await?), (vec![next.directory()], vec![]), "without former data");
    Ok(())
}

#[tokio::test]
async fn a_server_that_died_gives_the_end_of_its_wal_up_only_when_told_to() -> Result<(), Box<dyn Error>> {
    let shop = Shop::new().await?;
    let (server, unit) = (shop.archived.own.server(), shop.archived.own.container());
    let successor = Successor::of(&server, shop.recovery(Target::Position(shop.drop)).await?).await?;
    Box::pin(successor.stage(&server, &shop.archived.archiving)).await?;
    docker(&["kill", &unit], "")?;
    let refused = shop.prepare(&server, &successor, UnarchivedWal::Refuse).await;
    assert_matches!(refused, Err(PostgresError::Refused { .. }), "while the end of its WAL is on its disk alone");
    assert_eq!(docker(&["inspect", "--format", "{{.State.Running}}", &unit], "")?, "false", "a refusal starts no server that was dead before");
    let ready = shop.prepare(&server, &successor, UnarchivedWal::Abandon).await?;
    assert_eq!(ready.logins.passwordless, ["retired", "visitor"].map(str::to_owned).into(), "logins only the dead server knew");
    shop.install(&server, &successor).await?;
    assert_eq!(shop.rows().await?, Some(38), "rows before the position of the drop");
    Ok(())
}

#[rstest]
#[case::before_it_and_given_up(|_: bool, call: &Call| call.is_create(), Fault::LostReply)]
#[case::inside_it_and_given_up(|_: bool, call: &Call| call.is_rename(), Fault::LostReply)]
#[case::inside_it_and_repeated(|_: bool, call: &Call| call.is_rename(), Fault::CrashAfter)]
#[case::behind_it_and_repeated(|has_run: bool, call: &Call| has_run && call.is_create(), Fault::CrashAfter)]
#[tokio::test]
async fn an_exchange_of_servers_leaves_one_of_both_whole_when_it_is_cut(#[case] is_moment: fn(bool, &Call) -> bool, #[case] fault: Fault) -> Result<(), Box<dyn Error>> {
    let shop = Shop::new().await?;
    let (server, (ran, has_run), point) = (shop.archived.own.server(), watch::channel(false), fault.at(0));
    let successor = Successor::of(&server, shop.recovery(at(shop.before_drop)).await?).await?;
    Box::pin(successor.stage(&server, &shop.archived.archiving)).await?;
    shop.prepare(&server, &successor, UnarchivedWal::Refuse).await?;
    let (docker, _commands) = intercepted(server.container().docker, &point, move |call| is_moment(*has_run.borrow(), call))?;
    let cut = Container { docker: &docker, ..server.container() }.server(*server);
    let running = async |next: &Instance<'_>| {
        next.run(&shop.archived.own.configuration).await?;
        _ = ran.send_replace(true);
        Ok::<_, PostgresError>(())
    };
    let ended = point.run(Box::pin(successor.install(&cut, running))).await;
    assert!(point.is_reached(), "nothing was cut: {ended:?}");

    if fault == Fault::LostReply {
        match successor.undo(&server).await {
            Err(PostgresError::Refused { .. }) => (),
            undone => {
                undone?;
                assert_eq!((shop.rows().await?, shop.folders()?), (None, vec![FORMER.to_owned()]), "given up after {ended:?}");
                return Ok(());
            }
        }
    }
    shop.prepare(&server, &successor, UnarchivedWal::Refuse).await?;
    shop.install(&server, &successor).await?;
    successor.forget(&server).await?;
    assert_eq!((shop.rows().await?, shop.folders()?), (Some(38), vec![successor.directory()]), "rows of the instant after {ended:?} and a repeat, and folders without former data");
    Ok(())
}
