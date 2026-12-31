use core::assert_matches;
use core::error::Error;
use core::net::IpAddr;
use core::num::NonZero;
use core::time::Duration;
use std::collections::{BTreeMap, BTreeSet};

use futures::future::join_all;
use jiff::Timestamp;
use sqlx::{AssertSqlSafe, PgConnection};
use tokio::time::timeout;
use url::Host;
use zirbana_docker_tests::{Service, docker, unique_name};
use zirbana_postgres::connection::Tls;
use zirbana_postgres::docker::{Configuration, Container, Divergence, Instance, IsolatedServer, Joined, OfflineServer, Origin, RecoveryEnd, ReplicatedServer, Turn, WriterLocks};
use zirbana_postgres::installation::ADMINISTRATOR;
use zirbana_postgres::pgbackrest::{Archive, Archiving, BackupKind, LocalLock, Target};
use zirbana_postgres::replication::{Address, Contact, LastPosition, Member, MemberName, Membership, Mode, Nonvoter, Policy, StandbyLogin, Verdict};
use zirbana_postgres::statistics::Sample;
use zirbana_postgres::{Connection, Hosting, PostgresError, Server};
use zirbana_postgres_tests::{OwnServer, archive_in, eventually, image, login, sqlstate, unused_ports};

// --- [VALUES] --------------------------------------------------------------------------

const MEMBERS: [&str; 3] = ["postgres", "second", "third"];

const PATIENCE: Duration = Duration::from_mins(2);

const BROKEN_OFF: [&str; 3] = [
    "COPY (SELECT WHERE false) TO PROGRAM ': >>timelines.passed'",
    "SELECT pg_sleep(1) FROM pg_wal_replay_pause()",
    "COPY (SELECT WHERE false) TO PROGRAM 'echo pg_wal/00000002.history >>timelines.passed; : >pg_wal/00000002.history'",
];

// --- [TYPES] ---------------------------------------------------------------------------

pub(super) struct Cluster {
    pub(super) own: OwnServer,
    pub(super) addresses: BTreeMap<&'static str, (NonZero<u16>, Address)>,
    archiving: Option<Archiving>,
}

impl Cluster {
    async fn of(own: OwnServer, archiving: Option<Archiving>) -> Result<Self, Box<dyn Error>> {
        const FORWARD: &str = "port=5000; for member; do port=$((port + 1)); nc -lk -p $port -e nc $member 5432 & done; wait";
        let (forwarder, network, members) = (unique_name("zirbana-forwarder")?, own.docker.project.network().name, MEMBERS.map(|name| own.docker.project.container_name(name)));
        let program = ["run", "--detach", "--init", "--name", &forwarder, "--network", &network, "--entrypoint=sh", &zirbana_docker_tests::image("postgres_18")?, "-c", FORWARD, "sh"];
        docker(&[&program[..], &members.each_ref().map(String::as_str)].concat(), "")?;
        let forwarder = own.docker.container(&forwarder).await?.ok_or("the forwarder has ended")?;
        let host = match forwarder.addresses(&network).next().ok_or("the forwarder has no address beside the members")? {
            IpAddr::V4(address) => Host::Ipv4(address),
            IpAddr::V6(address) => Host::Ipv6(address),
        };
        let [second, third] = unused_ports()?;
        let ports = [own.ports[0], second, third];
        let addresses = MEMBERS.into_iter().zip(ports).zip(5_001_u16..).map(|((name, port), forwarded)| Ok((name, (port, Address { host: host.clone(), port: forwarded.try_into()?, .. }))));
        let addresses = addresses.collect::<Result<_, Box<dyn Error>>>()?;
        Ok(Self { own, addresses, archiving })
    }

    pub(super) async fn start(own: OwnServer, archiving: Option<Archiving>) -> Result<Self, Box<dyn Error>> {
        let cluster = Self::of(own, archiving).await?;
        cluster.own.server().issue_replication_login(&cluster.login()).await?;
        for name in ["second", "third"] {
            assert_eq!(cluster.run(name).await?, Some(Turn::Empty), "a new member before its data is copied");
            cluster.join(name, async |_, _| Ok(())).await?;
        }
        cluster.run("postgres").await?;
        cluster.streaming(&MEMBERS, "postgres").await?;
        Ok(cluster)
    }

    fn login(&self) -> StandbyLogin { StandbyLogin { user: "replicator".to_owned(), password: self.own.password.clone() } }

    fn membership(&self, name: &str) -> Result<Membership, Box<dyn Error>> {
        let others = self.addresses.iter().filter(|(other, _)| **other != name).map(|(other, (_, address))| Ok((other.parse()?, address.clone()))).collect::<Result<_, Box<dyn Error>>>()?;
        let stanza = self.archiving.as_ref().map(|archiving| archiving.stanza.clone());
        Ok(Membership { name: name.parse()?, others, login: self.login(), tls: Tls::Disabled, policy: Policy::new([].into(), 0)?, stanza, silence: Duration::from_secs(2) })
    }

    pub(super) fn address(&self, name: &str) -> Result<&(NonZero<u16>, Address), sqlx::Error> { self.addresses.get(name).ok_or_else(|| sqlx::Error::InvalidArgument(format!("no member {name}"))) }

    pub(super) fn instance<'cluster>(&'cluster self, name: &'cluster str) -> Result<Instance<'cluster>, sqlx::Error> {
        let own = self.own.server();
        let hosting = if name == MEMBERS[0] { own.hosting } else { Hosting::SelfHosted { pooler: None } };
        let administrator = Connection { port: self.address(name)?.0, ..own.administrator };
        Ok(Container { name, ..own.container() }.server(Server { administrator, hosting, ..*own }))
    }

    fn member(&self, name: &str) -> Result<ReplicatedServer, Box<dyn Error>> { Ok(ReplicatedServer::new(&self.instance(name)?.container(), self.membership(name)?)) }

    fn configuration(&self, name: &str) -> Result<Configuration, Box<dyn Error>> { Ok(Configuration { membership: Some(self.membership(name)?), ..self.own.configuration.clone() }) }

    async fn run(&self, name: &str) -> Result<Option<Turn>, Box<dyn Error>> { Ok(Box::pin(self.instance(name)?.run(&self.configuration(name)?)).await?) }

    async fn join<T>(&self, name: &str, inspect: impl AsyncFnOnce(&Divergence, OfflineServer<'_>) -> Result<T, Box<dyn Error>>) -> Result<Joined<T>, Box<dyn Error>> {
        let member = name.parse::<MemberName>()?;
        self.member(name)?.join(&self.own.docker, Nonvoter::new(&member, None)?, PATIENCE, inspect).await
    }

    // --- [TURNS]

    async fn turns(&self, names: &[&'static str], hold: impl Fn(&BTreeMap<&'static str, Turn>) -> bool) -> Result<BTreeMap<&'static str, Turn>, Box<dyn Error>> {
        let mut members = names.iter().map(|&name| Ok((name, self.member(name)?, WriterLocks::default()))).collect::<Result<Vec<_>, Box<dyn Error>>>()?;
        eventually(async || {
            let taken = join_all(members.iter_mut().map(async |(name, member, locks)| Ok::<_, PostgresError>((*name, member.turn(&self.own.docker, locks).await?)))).await;
            Ok(match taken.into_iter().collect::<Result<BTreeMap<_, _>, _>>() {
                Ok(turns) if hold(&turns) => Ok(turns),
                pending => Err(pending),
            })
        })
        .await
    }

    async fn streaming(&self, names: &[&'static str], writer: &str) -> Result<(), Box<dyn Error>> {
        let expected = |name: &str| if name == writer { Mode::Writing } else { Mode::Following };
        self.turns(names, |turns| turns.iter().all(|(name, turn)| turn.is_settled(expected(name)))).await.map(drop)
    }

    // --- [SESSIONS]

    async fn session(&self, name: &str) -> Result<PgConnection, sqlx::Error> { login(self.address(name)?.0, ADMINISTRATOR, &self.own.password, ADMINISTRATOR).await }

    pub(super) async fn execute(&self, name: &str, statements: &[&str]) -> Result<(), sqlx::Error> {
        let mut session = self.session(name).await?;
        for statement in statements {
            sqlx::raw_sql(AssertSqlSafe((*statement).to_owned())).execute(&mut session).await?;
        }
        Ok(())
    }

    async fn until(&self, name: &str, query: &'static str, expected: &str) -> Result<(), Box<dyn Error>> {
        let is_unknown = |failure: &sqlx::Error| matches!(failure, sqlx::Error::Database(answer) if answer.code().as_deref() == Some("42P01"));
        let settling = eventually(async || match sqlx::query_scalar::<_, Option<String>>(query).fetch_one(&mut self.session(name).await?).await {
            Ok(read) if read.as_deref() == Some(expected) => Ok(Ok(())),
            Err(failure) if !is_unknown(&failure) => Err(failure.into()),
            pending => Ok(Err(pending)),
        });
        let Err(pending) = settling.await else { return Ok(()) };
        let observing = self.addresses.keys().map(async |&member| Ok::<_, Box<dyn Error>>((member, Member::observe(&mut self.session(member).await?).await?)));
        Err(format!("`{query}` on {name}: {pending}, beside {:?}", join_all(observing).await).into())
    }

    pub(super) fn kill(&self, names: &[&str]) -> Result<(), Box<dyn Error>> { Ok(names.iter().try_for_each(|name| docker(&["kill", &self.own.docker.project.container_name(name)], "").map(drop))?) }
}

// --- [FIXTURES] ------------------------------------------------------------------------

pub(super) async fn one_server() -> Result<OwnServer, Box<dyn Error>> { OwnServer::of(Configuration { image: image("postgres")?, memory: const { NonZero::new(1 << 28) }, .. }).await }

fn are_kept(turns: &BTreeMap<&'static str, Turn>) -> bool { turns.values().all(|turn| matches!(turn, Turn::Kept { .. })) }

async fn holds_writer(session: &mut PgConnection) -> Result<bool, sqlx::Error> { sqlx::query_scalar("SELECT pg_try_advisory_lock(hashtextextended('writer', 0))").fetch_one(session).await }

// --- [TESTS] ---------------------------------------------------------------------------

#[tokio::test]
async fn a_last_writer_writes_again_once_it_heard_all_others_and_no_election_is_held() -> Result<(), Box<dyn Error>> {
    const CUT: &str = "SELECT string_agg(number::text, ' ') FROM cut";
    const RECEIVERS: &str = "SELECT count(*)::text FROM pg_stat_wal_receiver WHERE status = 'streaming'";
    let cluster = Cluster::start(one_server().await?, None).await?;
    let (writer, engine) = (cluster.member("postgres")?, &cluster.own.docker);
    let silence = async || Ok::<_, Box<dyn Error>>(Contact::observe(&mut cluster.session("second").await?).await?.silence());
    let mut electing = cluster.session("second").await?;
    assert_eq!((silence().await?, holds_writer(&mut electing).await?), (Some(Duration::ZERO), true), "a standby that streams, and nobody holds it while no duty runs");
    cluster.kill(&["postgres"])?;
    cluster.until("second", RECEIVERS, "0").await?;
    assert_matches!(silence().await?, Some(silent) if Duration::ZERO < silent && silent < PATIENCE, "since the writer ended");
    assert_matches!(writer.shutdown_checkpoint(engine, PATIENCE).await, Err(PostgresError::Refused { .. }), "the end of a server that sent nobody its last writes");
    let turns = cluster.turns(&MEMBERS, are_kept).await?;
    assert_matches!(&turns["postgres"], Turn::Kept { mode: Mode::Waiting, verdict: Verdict::Undecided { doubts }, .. } if doubts.len() == 1, "during an election at one standby");
    drop(electing);

    let attended = writer.attend(engine, Duration::from_millis(200), async |_| ());
    let excluding = async {
        cluster.streaming(&["second", "third"], "postgres").await?;
        assert!(!holds_writer(&mut cluster.session("second").await?).await?, "an election beside a writer that is attended");
        cluster.kill(&["third"])?;
        let changed = Configuration { settings: [("max_connections".to_owned(), "77".to_owned())].into(), ..cluster.configuration("postgres")? };
        assert_matches!(Box::pin(cluster.instance("postgres")?.run(&changed)).await, Err(PostgresError::Refused { .. }), "a restart after which the writer would wait for a silent member");
        Ok::<_, Box<dyn Error>>(cluster.execute("postgres", &["CREATE TABLE cut (number int); INSERT INTO cut VALUES (1)"]).await?)
    };
    tokio::select! {
        never = attended => never,
        outcome = excluding => outcome?,
    }

    cluster.kill(&["postgres", "second"])?;
    for returned in [&["postgres"][..], &["postgres", "second"]] {
        let turns = cluster.turns(returned, are_kept).await?;
        assert_matches!(&turns["postgres"], Turn::Kept { mode: Mode::Waiting, .. }, "after a power cut, with {returned:?}");
    }
    cluster.streaming(&MEMBERS, "postgres").await?;
    for name in MEMBERS {
        cluster.until(name, CUT, "1").await?;
    }
    engine.stop(&cluster.own.container()).await?;
    let end = writer.shutdown_checkpoint(engine, PATIENCE).await?.position();
    let received = sqlx::query_scalar::<_, bool>("SELECT pg_last_wal_receive_lsn() > CAST($1 AS pg_lsn)").bind(end.lsn.to_string());
    assert_eq!((end.timeline, received.fetch_one(&mut cluster.session("second").await?).await?), (1, true), "where a server that was shut down ends, and whether a standby has its log up to there");
    Ok(())
}

#[tokio::test]
async fn a_former_writer_shows_the_commits_only_it_has_before_it_follows() -> Result<(), Box<dyn Error>> {
    const ORDERS: &str = "SELECT string_agg(id::text, ' ' ORDER BY id) FROM shop.orders";
    const LONG: &str = "INSERT INTO shop.orders SELECT 2, string_agg(md5(part::text), '') FROM generate_series(1, 200) part";
    let cluster = Cluster::start(one_server().await?, None).await?;
    cluster.execute("postgres", &["CREATE SCHEMA shop; CREATE TABLE shop.orders (id int PRIMARY KEY, note text); INSERT INTO shop.orders VALUES (1, 'known')"]).await?;
    for name in ["second", "third"] {
        cluster.until(name, ORDERS, "1").await?;
    }
    cluster.streaming(&MEMBERS, "postgres").await?;
    cluster.kill(&["third", "second"])?;
    let alone = Timestamp::now();
    cluster.execute("postgres", &["CREATE TABLE shop.returns (id int)", LONG, "BEGIN; SAVEPOINT nested; INSERT INTO shop.returns VALUES (1); RELEASE nested; COMMIT"]).await?;
    cluster.kill(&["postgres"])?;
    let killed = Timestamp::now();

    cluster.turns(&["second", "third"], are_kept).await?;
    let last = LastPosition::heard_by(&Member::observe(&mut cluster.session("second").await?).await?);
    assert_matches!(last, Some(last) if last.position().timeline == 1 && last.observed_at() <= Some(alone));
    cluster.execute("second", &["SELECT pg_promote()", "CHECKPOINT", "INSERT INTO shop.orders VALUES (3, 'later')"]).await?;
    cluster.streaming(&["second", "third"], "second").await?;
    cluster.until("third", ORDERS, "1 3").await?;

    let returned = cluster.turns(&["postgres"], are_kept).await?;
    assert_matches!(&returned["postgres"], Turn::Kept { mode: Mode::Diverged, verdict: Verdict::Diverged { .. }, .. });
    let refused = sqlx::raw_sql("INSERT INTO shop.returns VALUES (2)").execute(&mut cluster.session("postgres").await?).await;
    assert_eq!(sqlstate(refused)?.as_deref(), Some("25006"), "a write beside the new writer");
    let unsaved = cluster.join("postgres", async |_, _| Err::<(), _>("the report was not written".into())).await;
    assert_eq!(unsaved.err().map(|failure| failure.to_string()).as_deref(), Some("the report was not written"), "nobody took the commits");
    let inspect = async |divergence: &Divergence, server: OfflineServer<'_>| {
        cluster.turns(&["postgres"], |turns| turns["postgres"] == Turn::Busy).await?;
        Ok((divergence.clone(), server.read::<u32>(ADMINISTRATOR, "SELECT to_json(count(*)) FROM shop.returns").await?))
    };
    let Joined::Rewound((Divergence { ahead, commits, .. }, returns)) = cluster.join("postgres", inspect).await? else { return Err("the former writer was copied".into()) };
    let changed = commits.iter().filter(|commit| !commit.tables.is_empty()).map(|commit| commit.tables.iter().map(ToString::to_string).collect::<Vec<_>>()).collect::<Vec<_>>();
    assert_eq!(changed, [["postgres.shop.returns"], ["postgres.shop.orders"], ["postgres.shop.returns"]], "{commits:?}");
    assert!(commits.iter().all(|commit| (alone..=killed).contains(&commit.at)), "{commits:?} between {alone} and {killed}");
    assert_eq!((ahead.to_string().as_str(), returns), ("second", vec![1]));

    cluster.streaming(&MEMBERS, "second").await?;
    cluster.until("postgres", ORDERS, "1 3").await?;
    cluster.until("postgres", "SELECT coalesce(to_regclass('shop.returns')::text, 'gone')", "gone").await
}

#[tokio::test]
async fn a_standby_with_an_invalidated_slot_catches_up_from_the_archive_or_is_made_again() -> Result<(), Box<dyn Error>> {
    const FILL: &str = "INSERT INTO filled SELECT generate_series(1, 1000)";
    const ROWS: &str = "SELECT count(*)::text FROM filled";
    let ((store, archiving), locks) = (archive_in(Service::rustfs, Duration::from_secs(2))?, tempfile::tempdir()?);
    let own = OwnServer::archived(&store, &archiving).await?;
    own.server().back_up(&archiving, &LocalLock::acquire(locks.path(), archiving.stanza.clone())?, Some(BackupKind::Full)).await?.ok_or("the server took no base backup")?;
    let mut cluster = Cluster::start(own, Some(archiving)).await?;
    cluster.kill(&["second", "third"])?;
    cluster.execute("postgres", &["CREATE TABLE filled (number int)", "ALTER SYSTEM SET max_slot_wal_keep_size = '1MB'", "SELECT pg_reload_conf()"]).await?;
    for _ in 0..3 {
        cluster.execute("postgres", &[FILL, "SELECT pg_switch_wal()"]).await?;
    }
    cluster.until("postgres", "SELECT count(*)::text FROM pg_ls_archive_statusdir() WHERE name LIKE '%.ready'", "0").await?;
    cluster.execute("postgres", &["CHECKPOINT", FILL, "CHECKPOINT", "ALTER SYSTEM RESET max_slot_wal_keep_size", "SELECT pg_reload_conf()"]).await?;
    cluster.until("postgres", "SELECT count(*)::text FROM pg_replication_slots WHERE invalidation_reason = 'wal_removed'", "2").await?;
    cluster.streaming(&["postgres", "second"], "postgres").await?;
    cluster.until("second", ROWS, "4000").await?;

    cluster.archiving = None;
    cluster.turns(&["third"], |turns| turns["third"].lacks_data()).await?;
    assert_matches!(cluster.join("third", async |_, _| Ok(())).await?, Joined::Copied(Origin::Member), "a standby that knows no archive");
    cluster.streaming(&MEMBERS, "postgres").await?;
    cluster.until("third", ROWS, "4000").await
}

#[tokio::test]
async fn a_standby_runs_with_the_limits_its_log_asks_for_and_takes_lower_ones_with_one_restart() -> Result<(), Box<dyn Error>> {
    const PAIR: [&str; 2] = ["postgres", "second"];
    const LIMIT: &str = "SELECT current_setting('max_connections')";
    const STARTED: &str = "SELECT pg_postmaster_start_time()::text";
    let limited = |limit: &str| BTreeMap::from([("max_connections".to_owned(), limit.to_owned())]);
    let own = OwnServer::of(Configuration { image: image("postgres")?, settings: limited("200"), memory: const { NonZero::new(1 << 28) }, .. }).await?;
    let mut cluster = Cluster::of(own, None).await?;
    cluster.addresses.remove("third");
    cluster.own.server().issue_replication_login(&cluster.login()).await?;

    cluster.own.configuration.settings = limited("60");
    cluster.run("second").await?;
    cluster.join("second", async |_, _| Ok(())).await?;
    cluster.until("second", LIMIT, "200").await?;
    cluster.run("postgres").await?;
    cluster.execute("postgres", &["CREATE TABLE lowered ()"]).await?;
    let replaying = cluster.until("second", "SELECT to_regclass('lowered')::text", "lowered");
    tokio::select! {
        replayed = replaying => replayed?,
        untaken = cluster.turns(&PAIR, |_| false) => drop(untaken?),
    }
    cluster.kill(&["second"])?;
    cluster.streaming(&PAIR, "postgres").await?;
    cluster.until("second", LIMIT, "60").await?;

    cluster.own.configuration.settings = limited("200");
    cluster.run("postgres").await?;
    cluster.execute("second", &["COPY (SELECT pid FROM pg_stat_wal_receiver) TO PROGRAM 'xargs --no-run-if-empty kill'"]).await?;
    cluster.until("second", "SELECT pg_get_wal_replay_pause_state()", "paused").await?;
    cluster.kill(&["postgres"])?;
    cluster.turns(&["second"], are_kept).await?;
    cluster.until("second", LIMIT, "200").await?;
    cluster.until("second", "SELECT pg_get_wal_replay_pause_state()", "not paused").await?;
    cluster.streaming(&PAIR, "postgres").await?;
    cluster.run("second").await?;
    let started = async || sqlx::query_scalar::<_, String>(STARTED).fetch_one(&mut cluster.session("second").await?).await;
    let (before, lowered) = (started().await?, Configuration { settings: limited("60"), ..cluster.configuration("second")? });
    let second = cluster.instance("second")?;
    Box::pin(second.run(&lowered)).await?;
    let left = second.setting_changes(&lowered).await?;
    assert_eq!(
        (started().await?, left.restart, left.after_replay),
        (before, BTreeSet::new(), BTreeSet::from(["max_connections".to_owned()])),
        "a limit that falls while the writer still runs with more"
    );
    cluster.kill(&["second"])?;
    cluster.streaming(&PAIR, "postgres").await?;
    cluster.until("second", LIMIT, "200").await
}

#[tokio::test]
async fn instants_of_an_outage_of_the_archive_stay_in_reach_after_the_loss_of_two_writers() -> Result<(), Box<dyn Error>> {
    const AWAY: &str = "ALTER SYSTEM SET archive_command = 'false'";
    const NOW: &str = "SELECT to_json(clock_timestamp()) #>> '{}'";
    const UNNOTED: &str = "COPY (SELECT) TO PROGRAM 'rm pg_wal/archive_status/00000003.history.ready'";
    let ((store, archiving), locks) = (archive_in(Service::rustfs, Duration::from_secs(2))?, tempfile::tempdir()?);
    let own = OwnServer::archived(&store, &archiving).await?;
    own.server().back_up(&archiving, &LocalLock::acquire(locks.path(), archiving.stanza.clone())?, Some(BackupKind::Full)).await?.ok_or("the server took no base backup")?;
    let cluster = Cluster::start(own, Some(archiving.clone())).await?;
    cluster.execute("postgres", &["CREATE TABLE sale (id int)", AWAY, "SELECT pg_reload_conf(), pg_sleep(1)"]).await?;
    cluster.execute("second", &[AWAY, "SELECT pg_reload_conf(), pg_sleep(1)"]).await?;
    let sell = async |writer: &'static str, standbys: &'static [&'static str]| {
        let mut before_last = Timestamp::UNIX_EPOCH;
        for _ in 0..3 {
            before_last = sqlx::query_scalar::<_, String>(NOW).fetch_one(&mut cluster.session(writer).await?).await?.parse()?;
            cluster.execute(writer, &["INSERT INTO sale VALUES (1)", "SELECT pg_switch_wal()", "CHECKPOINT"]).await?;
            cluster.streaming(&[&[writer][..], standbys].concat(), writer).await?;
            join_all(standbys.iter().map(|name| cluster.execute(name, &["CHECKPOINT"]))).await.into_iter().collect::<Result<(), _>>()?;
        }
        Ok::<_, Box<dyn Error>>(before_last)
    };

    let first = sell("postgres", &["second", "third"]).await?;
    cluster.kill(&["postgres"])?;
    cluster.execute("second", &["SELECT pg_promote()"]).await?;
    let second = sell("second", &["third"]).await?;
    cluster.execute("third", &[AWAY, "SELECT pg_reload_conf(), pg_sleep(1)"]).await?;
    cluster.kill(&["second"])?;
    cluster.execute("third", &["SELECT pg_promote()", UNNOTED, "ALTER SYSTEM RESET archive_command", "SELECT pg_reload_conf()"]).await?;
    cluster.streaming(&["third"], "third").await?;
    cluster.instance("third")?.prepare_archive(&LocalLock::acquire(locks.path(), archiving.stanza.clone())?).await?;
    cluster.until("third", "SELECT count(*)::text FROM pg_replication_slots WHERE slot_name = 'unarchived_wal'", "0").await?;
    cluster.until("third", "SELECT count(*)::text FROM pg_ls_archive_statusdir() WHERE name LIKE '%.ready'", "0").await?;

    let writer = cluster.instance("third")?;
    writer.archive_through(Timestamp::now(), PATIENCE).await?;
    let archive = writer.archive(&archiving.stanza, &Archive::default()).await?;
    let lines = archive.intervals().map(|interval| (interval.timeline, interval.followed)).collect::<Vec<_>>();
    assert_eq!(lines, [(1, 2), (2, 3), (3, 3)], "each timeline leads into the next one, as its last segment is stored under the later one alone: {archive:?}");
    for (at, expected) in [(first, 2), (second, 5)] {
        let recovery = Target::Instant { at, timeline: None }.resolve(&archive)?;
        let sales = async |isolated: IsolatedServer<'_>, _: RecoveryEnd| isolated.read::<u32>(ADMINISTRATOR, "SELECT to_json(count(*)) FROM sale").await;
        assert_eq!(Box::pin(writer.container().with_recovered(&archiving, &recovery, None, sales)).await?, [expected], "sales until {at}, while no server could archive");
    }
    Ok(())
}

#[tokio::test]
async fn a_member_is_made_once_and_never_over_other_data() -> Result<(), Box<dyn Error>> {
    let cluster = Cluster::of(one_server().await?, None).await?;
    cluster.own.server().issue_replication_login(&cluster.login()).await?;
    cluster.execute("postgres", &["CREATE TABLE ours (id int)"]).await?;
    cluster.run("second").await?;
    for interrupted in [500, 1_500, 3_000] {
        drop(timeout(Duration::from_millis(interrupted), cluster.join("second", async |_, _| Ok(()))).await);
    }
    cluster.join("second", async |_, _| Ok(())).await?;
    cluster.until("second", "SELECT to_regclass('ours')::text", "ours").await?;

    Box::pin(cluster.instance("third")?.run(&Configuration { membership: None, ..cluster.configuration("third")? })).await?;
    cluster.execute("third", &["CREATE TABLE theirs (id int)"]).await?;
    let refused = cluster.join("third", async |_, _| Ok(())).await.err().ok_or("a server of another cluster was replaced")?;
    assert_matches!(*refused.downcast::<PostgresError>()?, PostgresError::Refused { .. });
    cluster.until("third", "SELECT to_regclass('theirs')::text", "theirs").await
}

#[tokio::test]
async fn a_promotion_that_broke_off_is_undone_or_keeps_off_the_timeline_of_the_lost_writer() -> Result<(), Box<dyn Error>> {
    const REPLAY: &str = "SELECT concat_ws(' ', pg_get_wal_replay_pause_state(), (pg_stat_file('pg_wal/00000002.history', true)).size IS NOT NULL)";
    const WRITER: &str = "
        SELECT concat_ws(' ', CASE WHEN NOT pg_is_in_recovery() THEN (pg_split_walfile_name(pg_walfile_name(pg_current_wal_lsn()))).timeline_id END,
            (pg_stat_file('pg_wal/00000002.history', true)).size IS NOT NULL, (pg_stat_file('timelines.passed', true)).size IS NOT NULL)";
    let cluster = Cluster::start(one_server().await?, None).await?;
    let mut electing = cluster.session("second").await?;
    sqlx::raw_sql("SELECT pg_advisory_lock(hashtextextended('promotion', 0))").execute(&mut electing).await?;
    cluster.execute("second", &BROKEN_OFF).await?;
    cluster.turns(&["second"], are_kept).await?;
    cluster.until("second", REPLAY, "paused t").await?;
    drop(electing);
    cluster.turns(&["second"], are_kept).await?;
    cluster.until("second", REPLAY, "not paused f").await?;

    cluster.execute("second", &BROKEN_OFF).await?;
    cluster.kill(&["second"])?;
    cluster.streaming(&MEMBERS, "postgres").await?;
    cluster.execute("second", &["SELECT pg_wal_replay_pause()"]).await?;
    cluster.turns(&["second"], are_kept).await?;
    cluster.until("second", REPLAY, "paused f").await?;

    cluster.kill(&["postgres"])?;
    cluster.execute("second", &["SELECT pg_wal_replay_resume()"]).await?;
    cluster.execute("second", &[&BROKEN_OFF[..], &["SELECT pg_promote(false)"]].concat()).await?;
    cluster.turns(&["second"], |turns| turns["second"].is_settled(Mode::Writing)).await?;
    cluster.until("second", WRITER, "3 t f").await
}
