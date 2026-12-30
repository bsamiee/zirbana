use core::error::Error;
use core::net::{IpAddr, Ipv4Addr};
use core::num::NonZero;
use core::time::Duration;
use std::collections::{BTreeMap, BTreeSet};
use std::io;

use futures::future::join_all;
use jiff::Timestamp;
use rstest::rstest;
use sqlx::{AssertSqlSafe, PgConnection};
use tokio::net::TcpListener;
use tokio::time::{sleep, timeout};
use url::Host;
use zirbana_docker_tests::{Service, docker, unique_name};
use zirbana_postgres::connection::Tls;
use zirbana_postgres::docker::{Configuration, Container, DivergedServer, Divergence, Instance, Joined, Origin, Reception, ReplicatedServer, Turn, WriterLocks};
use zirbana_postgres::installation::ADMINISTRATOR;
use zirbana_postgres::pgbackrest::{Archiving, BackupKind, LocalLock};
use zirbana_postgres::replication::{Address, Contact, LastPosition, MemberName, Membership, Mode, Nonvoter, Policy, StandbyLogin, Verdict};
use zirbana_postgres::statistics::Sample;
use zirbana_postgres::{Connection, Hosting, PostgresError, Server};
use zirbana_postgres_tests::{OwnServer, archive_in, image, login, sqlstate};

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
    archiving: Option<Archiving>,
    pub(super) addresses: BTreeMap<&'static str, (NonZero<u16>, Address)>,
}

impl Cluster {
    async fn of(own: OwnServer, archiving: Option<Archiving>) -> Result<Self, Box<dyn Error>> {
        const FORWARD: &str = "port=5000; for member; do port=$((port + 1)); nc -lk -p $port -e nc $member 5432 & done; wait";
        let (forwarder, network, members) = (unique_name("zirbana-forwarder")?, own.project.network().name, MEMBERS.map(|name| own.project.container_name(name)));
        let program = ["run", "--detach", "--init", "--name", &forwarder, "--network", &network, "--entrypoint=sh", &zirbana_docker_tests::image("postgres_18")?, "-c", FORWARD, "sh"];
        docker(&[&program[..], &members.each_ref().map(String::as_str)].concat(), "")?;
        let forwarder = own.docker.container(&forwarder).await?.ok_or("the forwarder has ended")?;
        let host = match forwarder.addresses(&network).next().ok_or("the forwarder has no address beside the members")? {
            IpAddr::V4(address) => Host::Ipv4(address),
            IpAddr::V6(address) => Host::Ipv6(address),
        };
        let mut addresses = BTreeMap::new();
        for (name, forwarded) in MEMBERS.into_iter().zip(5_001_u16..) {
            let port = if name == MEMBERS[0] { own.ports[0] } else { port_of(&TcpListener::bind((Ipv4Addr::LOCALHOST, 0)).await?)? };
            addresses.insert(name, (port, Address { host: host.clone(), port: forwarded.try_into()?, .. }));
        }
        Ok(Self { own, archiving, addresses })
    }

    pub(super) async fn start(own: OwnServer, archiving: Option<Archiving>) -> Result<Self, Box<dyn Error>> {
        let cluster = Self::of(own, archiving).await?;
        cluster.own.server().issue_replication_login(&cluster.login()).await?;
        for name in ["second", "third"] {
            cluster.add(name).await?;
        }
        cluster.run("postgres").await?;
        cluster.streaming(&MEMBERS, "postgres").await?;
        Ok(cluster)
    }

    fn port(&self, name: &str) -> NonZero<u16> { self.addresses.get(name).map_or(self.own.ports[0], |&(port, _)| port) }

    fn login(&self) -> StandbyLogin { StandbyLogin { user: "replicator".to_owned(), password: self.own.password.clone() } }

    fn membership(&self, name: &str) -> Result<Membership, Box<dyn Error>> {
        let others = self.addresses.iter().filter(|(other, _)| **other != name).map(|(other, (_, address))| Ok((other.parse()?, address.clone()))).collect::<Result<_, Box<dyn Error>>>()?;
        let (policy, stanza) = (Policy::new(BTreeSet::new(), 0)?, self.archiving.as_ref().map(|archiving| archiving.stanza.clone()));
        Ok(Membership { name: name.parse()?, others, login: self.login(), tls: Tls::Disabled, policy, stanza, silence: Duration::from_secs(2) })
    }

    pub(super) fn instance<'cluster>(&'cluster self, name: &'cluster str) -> Instance<'cluster> {
        let own = self.own.server();
        let administrator = Connection { port: self.port(name), ..own.administrator };
        let hosting = if name == MEMBERS[0] { own.hosting } else { Hosting::SelfHosted { pooler: None } };
        Container { name, ..own.container() }.server(Server { administrator, hosting, ..*own })
    }

    fn member(&self, name: &str) -> Result<ReplicatedServer, Box<dyn Error>> { Ok(ReplicatedServer::new(&self.instance(name).container(), self.membership(name)?)) }

    fn configuration(&self, name: &str) -> Result<Configuration, Box<dyn Error>> { Ok(Configuration { membership: Some(self.membership(name)?), ..self.own.configuration(&BTreeMap::new()) }) }

    async fn run(&self, name: &str) -> Result<Option<Turn>, Box<dyn Error>> { Ok(Box::pin(self.instance(name).run(&self.configuration(name)?)).await?) }

    async fn add(&self, name: &str) -> Result<Joined<()>, Box<dyn Error>> {
        let turn = self.run(name).await?;
        assert_eq!(turn, Some(Turn::Empty), "a new member before its data is copied");
        self.join(name, async |_, _| Ok(())).await
    }

    async fn join<T>(&self, name: &str, inspect: impl AsyncFnOnce(&Divergence, DivergedServer<'_>) -> Result<T, Box<dyn Error>>) -> Result<Joined<T>, Box<dyn Error>> {
        let member = name.parse::<MemberName>()?;
        self.member(name)?.join(&self.own.docker, Nonvoter::new(&member, None)?, PATIENCE, inspect).await
    }

    // --- [TURNS]

    async fn turns(&self, names: &[&'static str], hold: impl Fn(&BTreeMap<&'static str, Turn>) -> bool) -> Result<BTreeMap<&'static str, Turn>, Box<dyn Error>> {
        let mut members = names.iter().map(|&name| Ok((name, self.member(name)?, WriterLocks::default()))).collect::<Result<Vec<_>, Box<dyn Error>>>()?;
        let mut last = String::new();
        let turning = async {
            loop {
                let taken = join_all(members.iter_mut().map(async |(name, member, locks)| (*name, member.turn(&self.own.docker, locks).await))).await;
                last = format!("{taken:?}");
                match taken.into_iter().map(|(name, turn)| Ok((name, turn?))).collect::<Result<BTreeMap<_, _>, PostgresError>>() {
                    Ok(turns) if hold(&turns) => break turns,
                    Ok(_) | Err(_) => sleep(Duration::from_millis(100)).await,
                }
            }
        };
        let taken = timeout(PATIENCE, turning).await;
        taken.map_err(|_elapsed| last.into())
    }

    async fn streaming(&self, names: &[&'static str], writer: &str) -> Result<(), Box<dyn Error>> {
        let is_settled = |(name, turn): (&&str, &Turn)| match turn {
            Turn::Kept { mode: Mode::Writing, .. } => *name == writer,
            Turn::Kept { reception: Some(Reception::Streaming), .. } => *name != writer,
            _ => false,
        };
        self.turns(names, |turns| turns.iter().all(is_settled)).await.map(drop)
    }

    // --- [SESSIONS]

    async fn session(&self, name: &str) -> Result<PgConnection, sqlx::Error> { login(self.port(name), ADMINISTRATOR, &self.own.password, ADMINISTRATOR).await }

    pub(super) async fn execute(&self, name: &str, statements: &[&str]) -> Result<(), sqlx::Error> {
        let mut session = self.session(name).await?;
        for statement in statements {
            sqlx::raw_sql(AssertSqlSafe((*statement).to_owned())).execute(&mut session).await?;
        }
        Ok(())
    }

    async fn read(&self, name: &str, query: &'static str) -> Result<Option<String>, sqlx::Error> { sqlx::query_scalar(query).fetch_one(&mut self.session(name).await?).await }

    async fn until(&self, name: &str, query: &'static str, expected: &str) -> Result<(), Box<dyn Error>> {
        let mut last = None;
        let reading = async {
            while last.as_deref() != Some(expected) {
                sleep(Duration::from_millis(100)).await;
                last = self.read(name, query).await?;
            }
            Ok::<_, sqlx::Error>(())
        };
        let read = timeout(PATIENCE, reading).await;
        Ok(read.map_err(|_elapsed| format!("{last:?} on {name} instead of {expected}"))??)
    }

    pub(super) fn kill(&self, names: &[&str]) -> Result<(), Box<dyn Error>> {
        let containers = names.iter().map(|name| self.own.project.container_name(name)).collect::<Vec<_>>();
        docker(&[&["kill"], containers.iter().map(String::as_str).collect::<Vec<_>>().as_slice()].concat(), "")?;
        Ok(())
    }
}

// --- [FIXTURES] ------------------------------------------------------------------------

pub(super) fn port_of(listener: &TcpListener) -> io::Result<NonZero<u16>> { NonZero::new(listener.local_addr()?.port()).ok_or_else(|| io::Error::other("the system gave port 0")) }

pub(super) async fn one_server() -> Result<OwnServer, Box<dyn Error>> { OwnServer::of(Configuration { image: image("postgres")?, memory: const { NonZero::new(1 << 28) }, .. }).await }

fn modes(turns: &BTreeMap<&'static str, Turn>) -> Option<Vec<Mode>> { turns.values().map(|turn| if let Turn::Kept { mode, .. } = turn { Some(*mode) } else { None }).collect() }

// --- [TESTS] ---------------------------------------------------------------------------

#[tokio::test]
async fn after_a_power_cut_nobody_writes_until_the_last_writer_heard_all_others() -> Result<(), Box<dyn Error>> {
    let cluster = Cluster::start(one_server().await?, None).await?;
    cluster.execute("postgres", &["CREATE TABLE cut (number int)"]).await?;
    for (cut, order) in [["postgres", "second", "third"], ["second", "postgres", "third"], ["third", "second", "postgres"]].into_iter().enumerate() {
        cluster.execute("postgres", &[&format!("INSERT INTO cut VALUES ({cut})")]).await?;
        cluster.kill(&MEMBERS)?;
        for returned in [&order[..1], &order[..2]] {
            let turns = cluster.turns(returned, |turns| modes(turns).is_some()).await?;
            assert!(modes(&turns).is_some_and(|modes| !modes.contains(&Mode::Writing)), "{turns:?} with {returned:?} of {order:?}");
        }
        cluster.streaming(&MEMBERS, "postgres").await?;
        for name in MEMBERS {
            cluster.until(name, "SELECT string_agg(number::text, ' ' ORDER BY number) FROM cut", ["0", "0 1", "0 1 2"][cut]).await?;
        }
    }
    Ok(())
}

#[tokio::test]
async fn a_former_writer_shows_the_commits_only_it_has_before_it_follows() -> Result<(), Box<dyn Error>> {
    const ORDERS: &str = "SELECT string_agg(id::text, ' ' ORDER BY id) FROM shop.orders";
    let cluster = Cluster::start(one_server().await?, None).await?;
    cluster.execute("postgres", &["CREATE SCHEMA shop; CREATE TABLE shop.orders (id int PRIMARY KEY, note text); INSERT INTO shop.orders VALUES (1, 'known')"]).await?;
    for name in ["second", "third"] {
        cluster.until(name, ORDERS, "1").await?;
    }
    cluster.streaming(&MEMBERS, "postgres").await?;
    cluster.kill(&["second", "third"])?;
    let alone = Timestamp::now();
    let long = "INSERT INTO shop.orders SELECT 2, string_agg(md5(part::text), '') FROM generate_series(1, 200) part";
    cluster.execute("postgres", &["CREATE TABLE shop.returns (id int)", long, "BEGIN; SAVEPOINT nested; INSERT INTO shop.returns VALUES (1); RELEASE nested; COMMIT"]).await?;
    cluster.kill(&["postgres"])?;
    let killed = Timestamp::now();

    cluster.turns(&["second", "third"], |turns| modes(turns) == Some(vec![Mode::Following; 2])).await?;
    let last = LastPosition::saved(&mut cluster.session("second").await?).await?;
    assert!(matches!(last, Some(LastPosition::Observed { position, at }) if position.timeline == 1 && at <= alone), "{last:?}");
    cluster.execute("second", &["SELECT pg_promote()", "CHECKPOINT", "INSERT INTO shop.orders VALUES (3, 'later')"]).await?;
    cluster.streaming(&["second", "third"], "second").await?;
    cluster.until("third", ORDERS, "1 3").await?;

    let returned = cluster.turns(&["postgres"], |turns| modes(turns).is_some()).await?;
    assert!(matches!(&returned["postgres"], Turn::Kept { mode: Mode::Diverged, verdict: Verdict::Diverged { .. }, .. }), "{returned:?}");
    let refused = sqlx::raw_sql("INSERT INTO shop.returns VALUES (2)").execute(&mut cluster.session("postgres").await?).await;
    assert_eq!(sqlstate(refused)?.as_deref(), Some("25006"), "a write beside the new writer");
    let refused = cluster.join("postgres", async |_, _| Err::<(), _>("the report was not written".into())).await;
    assert!(refused.is_err(), "{refused:?} after nobody took the commits");
    let inspect = async |divergence: &Divergence, server: DivergedServer<'_>| {
        let attending = cluster.turns(&["postgres"], |turns| matches!(turns["postgres"], Turn::Busy)).await?;
        Ok((divergence.clone(), server.read::<u32>(ADMINISTRATOR, "SELECT to_json(count(*)) FROM shop.returns").await?, attending))
    };
    let joined = cluster.join("postgres", inspect).await?;
    let Joined::Rewound((Divergence { ahead, commits, .. }, returns, _)) = joined else { return Err(format!("{joined:?}").into()) };
    let changed = commits.iter().filter(|commit| !commit.tables.is_empty()).map(|commit| commit.tables.iter().map(ToString::to_string).collect::<Vec<_>>()).collect::<Vec<_>>();
    assert_eq!(changed, [["postgres.shop.returns"], ["postgres.shop.orders"], ["postgres.shop.returns"]], "{commits:?}");
    assert!(commits.iter().all(|commit| (alone..=killed).contains(&commit.at)), "{commits:?} between {alone} and {killed}");
    assert_eq!((ahead.to_string().as_str(), returns), ("second", vec![1]));

    cluster.streaming(&MEMBERS, "second").await?;
    cluster.until("postgres", ORDERS, "1 3").await?;
    assert_eq!(cluster.read("postgres", "SELECT to_regclass('shop.returns')::text").await?, None, "a table only the former writer had");
    Ok(())
}

#[rstest]
#[case::covered_by_the_archive(true)]
#[case::covered_by_nothing(false)]
#[tokio::test]
async fn a_standby_with_an_invalidated_slot_catches_up_or_is_made_again(#[case] is_archived: bool) -> Result<(), Box<dyn Error>> {
    let archive = is_archived.then(|| archive_in(Service::rustfs, Duration::from_secs(2))).transpose()?;
    let own = match &archive {
        Some((store, archiving)) => OwnServer::archived(store, archiving).await?,
        None => one_server().await?,
    };
    let archiving = archive.as_ref().map(|(_, archiving)| archiving.clone());
    if let Some(archiving) = &archiving {
        own.server().back_up(archiving, &LocalLock::acquire(tempfile::tempdir()?.path(), archiving.stanza.clone())?, Some(BackupKind::Full)).await?.ok_or("the server took no base backup")?;
    }
    let cluster = Cluster::start(own, archiving.clone()).await?;
    cluster.kill(&["third"])?;
    let fill = "INSERT INTO filled SELECT generate_series(1, 1000)";
    cluster.execute("postgres", &["CREATE TABLE filled (number int)", "ALTER SYSTEM SET max_slot_wal_keep_size = '1MB'", "SELECT pg_reload_conf()"]).await?;
    for _ in 0..3 {
        cluster.execute("postgres", &[fill, "SELECT pg_switch_wal()"]).await?;
    }
    if is_archived {
        cluster.until("postgres", "SELECT count(*)::text FROM pg_ls_archive_statusdir() WHERE name LIKE '%.ready'", "0").await?;
    }
    cluster.execute("postgres", &["CHECKPOINT", fill, "CHECKPOINT", "ALTER SYSTEM RESET max_slot_wal_keep_size", "SELECT pg_reload_conf()"]).await?;
    cluster.until("postgres", "SELECT invalidation_reason FROM pg_replication_slots WHERE slot_name = 'third'", "wal_removed").await?;

    if !is_archived {
        cluster.turns(&["third"], |turns| matches!(turns.get("third"), Some(Turn::Kept { reception: Some(Reception::Outdated), .. }))).await?;
        let joined = cluster.join("third", async |_, _| Ok(())).await?;
        assert!(matches!(joined, Joined::Copied(Origin::Member)), "{joined:?}");
    }
    cluster.streaming(&MEMBERS, "postgres").await?;
    cluster.until("third", "SELECT count(*)::text FROM filled", "4000").await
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
    assert_eq!(cluster.read("second", "SELECT to_regclass('ours')::text").await?.as_deref(), Some("ours"));

    let foreign = Configuration { membership: None, ..cluster.configuration("third")? };
    Box::pin(cluster.instance("third").run(&foreign)).await?;
    cluster.execute("third", &["CREATE TABLE theirs (id int)"]).await?;
    let refused = cluster.join("third", async |_, _| Ok(())).await;
    assert!(refused.is_err(), "{refused:?} for a server of another cluster");
    assert_eq!(cluster.read("third", "SELECT to_regclass('theirs')::text").await?.as_deref(), Some("theirs"));
    Ok(())
}

#[tokio::test]
async fn a_last_writer_and_an_election_exclude_each_other() -> Result<(), Box<dyn Error>> {
    let cluster = Cluster::start(one_server().await?, None).await?;
    let mut electing = cluster.session("second").await?;
    let hold = async |session: &mut PgConnection| sqlx::query_scalar::<_, bool>("SELECT pg_try_advisory_lock(hashtextextended('writer', 0))").fetch_one(session).await;
    assert!(hold(&mut electing).await?, "nobody holds a standby while no duty runs");
    cluster.kill(&["postgres"])?;
    let turns = cluster.turns(&MEMBERS, |turns| modes(turns).is_some()).await?;
    assert!(matches!(&turns["postgres"], Turn::Kept { mode: Mode::Waiting, verdict: Verdict::Undecided { doubts }, .. } if doubts.len() == 1), "{turns:?} during an election at one standby");
    drop(electing);

    let writer = cluster.member("postgres")?;
    let attended = writer.attend(&cluster.own.docker, Duration::from_millis(200), async |_| ());
    let excluded = async {
        cluster.streaming(&["second", "third"], "postgres").await?;
        let mut electing = cluster.session("second").await?;
        assert!(!hold(&mut electing).await?, "an election beside a writer that is attended");
        Ok::<_, Box<dyn Error>>(())
    };
    tokio::select! {
        never = attended => never,
        outcome = excluded => outcome,
    }
}

#[tokio::test]
async fn a_writer_is_not_restarted_while_a_member_is_silent() -> Result<(), Box<dyn Error>> {
    let cluster = Cluster::start(one_server().await?, None).await?;
    cluster.kill(&["third"])?;
    let limits = [("max_connections".to_owned(), "77".to_owned())].into();
    let changed = Configuration { settings: limits, ..cluster.configuration("postgres")? };
    let refused = Box::pin(cluster.instance("postgres").run(&changed)).await;
    assert!(refused.is_err(), "{refused:?} would leave nobody to write");
    Ok(cluster.execute("postgres", &["CREATE TABLE written (id int)"]).await?)
}

#[tokio::test]
async fn a_server_tells_where_its_log_ends_once_it_was_shut_down_and_not_after_a_crash() -> Result<(), Box<dyn Error>> {
    let cluster = Cluster::start(one_server().await?, None).await?;
    let (member, docker) = (cluster.member("postgres")?, &cluster.own.docker);
    cluster.kill(&["postgres"])?;
    let crashed = member.shutdown_checkpoint(docker, PATIENCE).await;
    assert!(crashed.is_err(), "{crashed:?} of a server that sent nobody its last writes");
    cluster.streaming(&MEMBERS, "postgres").await?;
    docker.stop(&cluster.own.container()).await?;
    let end = LastPosition::Final(member.shutdown_checkpoint(docker, PATIENCE).await?).position();
    let received = sqlx::query_scalar::<_, bool>("SELECT pg_last_wal_receive_lsn() > CAST($1 AS pg_lsn)").bind(end.lsn.to_string());
    assert_eq!((end.timeline, received.fetch_one(&mut cluster.session("second").await?).await?), (1, true), "its timeline, and whether a standby has the log up to there");
    Ok(())
}

#[tokio::test]
async fn a_standby_tells_how_long_it_has_not_heard_its_writer() -> Result<(), Box<dyn Error>> {
    const RECEIVERS: &str = "SELECT count(*)::text FROM pg_stat_wal_receiver WHERE status = 'streaming'";
    let cluster = Cluster::start(one_server().await?, None).await?;
    cluster.streaming(&MEMBERS, "postgres").await?;
    let silence = async || Ok::<_, Box<dyn Error>>(Contact::observe(&mut cluster.session("second").await?).await?.silence());
    assert_eq!(silence().await?, Some(Duration::ZERO), "while it streams");
    cluster.kill(&["postgres"])?;
    cluster.until("second", RECEIVERS, "0").await?;
    let silent = silence().await?.ok_or("a time at which it heard the writer")?;
    assert!(Duration::ZERO < silent && silent < PATIENCE, "{silent:?} after the writer ended");
    Ok(())
}

#[tokio::test]
async fn a_member_whose_promotion_broke_off_follows_again_and_keeps_a_pause_somebody_else_made() -> Result<(), Box<dyn Error>> {
    const IS_PAUSED: &str = "SELECT concat_ws(' ', pg_get_wal_replay_pause_state(), (pg_stat_file('pg_wal/00000002.history', true)).size IS NOT NULL)";
    let cluster = Cluster::start(one_server().await?, None).await?;
    let mut electing = cluster.session("second").await?;
    sqlx::raw_sql("SELECT pg_advisory_lock(hashtextextended('promotion', 0))").execute(&mut electing).await?;
    cluster.execute("second", &BROKEN_OFF).await?;
    cluster.turns(&["second"], |turns| modes(turns).is_some()).await?;
    cluster.until("second", IS_PAUSED, "paused t").await?;
    drop(electing);
    cluster.turns(&["second"], |turns| modes(turns).is_some()).await?;
    cluster.until("second", IS_PAUSED, "not paused f").await?;

    cluster.execute("second", &BROKEN_OFF).await?;
    cluster.kill(&["second"])?;
    cluster.streaming(&MEMBERS, "postgres").await?;
    cluster.execute("second", &["SELECT pg_wal_replay_pause()"]).await?;
    cluster.turns(&["second"], |turns| modes(turns).is_some()).await?;
    cluster.until("second", IS_PAUSED, "paused f").await
}

#[tokio::test]
async fn a_promotion_whose_session_ends_at_once_keeps_off_the_timeline_of_the_lost_writer() -> Result<(), Box<dyn Error>> {
    const STATE: &str = "
        SELECT concat_ws(' ', CASE WHEN NOT pg_is_in_recovery() THEN (pg_split_walfile_name(pg_walfile_name(pg_current_wal_lsn()))).timeline_id END,
            (pg_stat_file('pg_wal/00000002.history', true)).size IS NOT NULL, (pg_stat_file('timelines.passed', true)).size IS NOT NULL)";
    let cluster = Cluster::start(one_server().await?, None).await?;
    cluster.kill(&["postgres"])?;
    cluster.execute("second", &[&BROKEN_OFF[..], &["SELECT pg_promote(false)"]].concat()).await?;
    cluster.turns(&["second"], |turns| modes(turns).is_some_and(|modes| modes == [Mode::Writing])).await?;
    cluster.until("second", STATE, "3 t f").await
}
