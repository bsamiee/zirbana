use core::cell::Cell;
use core::sync::atomic::{AtomicBool, Ordering};
use core::{assert_matches, error::Error, future::ready, iter, mem, net::Ipv4Addr, num::NonZero, time::Duration};
use std::collections::{BTreeMap, BTreeSet};
use std::{io, sync::Arc};

use futures::future::join_all;
use secrecy::SecretString;
use sqlx::{AssertSqlSafe, Connection};
use tokio::io::{AsyncReadExt, AsyncWriteExt, copy_bidirectional};
use tokio::net::{TcpListener, TcpStream};
use tokio::sync::{Barrier, watch};
use tokio::task::JoinSet;
use tokio::time::{Instant, sleep, timeout};
use url::Host;
use zirbana_docker_tests::docker;
use zirbana_faults::{Fault, sweep, wire};
use zirbana_postgres::connection::{Access, Tls};
use zirbana_postgres::docker::{Container, MemberAddress, PoolerConfiguration, Router, Undrained};
use zirbana_postgres::installation::{PORT, RoleNames};
use zirbana_postgres::pgbouncer::{Pooler, PoolerLimits, Routes, Timeline, Traffic, UserLimits};
use zirbana_postgres::roles::{IssuedLogin, OpenTransactions, PoolerChanges, Principal};
use zirbana_postgres::{DatabaseSpec, Demand, PostgresError, Server, ServerSpec};
use zirbana_postgres_tests::{OwnServer, eventually, image, login, sqlstate, unused_ports};

use super::intercepted;
use super::standbys::{Cluster, one_server};
use crate::fixtures::database_spec;

// --- [VALUES] --------------------------------------------------------------------------

const PATIENCE: Duration = Duration::from_mins(1);

const SESSIONS: &str = "SELECT count(*) FROM pg_stat_activity WHERE usename LIKE 'shop%'";

// --- [FIXTURES] ------------------------------------------------------------------------

async fn started() -> Result<OwnServer, Box<dyn Error>> { OwnServer::start(image("postgres")?, &BTreeMap::new()).await }

fn beside<'own>(own: &'own OwnServer, name: &'own str) -> io::Result<Pooler<'own>> { unused_ports().map(|[port]| Container { docker: &own.docker, name, .. }.pooler(port, &own.password)) }

fn to(database: &str, host: &str) -> Routes { Routes::fixed([database], &Host::Domain(host.to_owned()), PORT) }

async fn served(server: &Server<'_>, roles: &RoleNames) -> Result<BTreeMap<String, SecretString>, PostgresError> {
    let databases = vec![DatabaseSpec { demand: Demand { reserved_connections: 5, .. }, ..database_spec(roles) }];
    server.reconcile(&ServerSpec { databases, credentials: roles.iter().map(|role| (role, server.administrator.password)).collect(), .. }).await?;
    server.login_secrets(&roles.runtime()).await
}

fn configured(logins: BTreeMap<String, SecretString>, connections: u64, routes: Routes) -> Result<PoolerConfiguration, Box<dyn Error>> {
    let users = logins.keys().map(|login| (login.clone(), UserLimits { pool_size: connections, connections, clients: 100 })).collect();
    Ok(PoolerConfiguration { image: image("postgres")?, logins, limits: PoolerLimits { clients: 1_000, users }, routes, .. })
}

async fn trading<T>(port: NonZero<u16>, (user, password): (&str, &SecretString), change: impl Future<Output = Result<T, Box<dyn Error>>>) -> Result<T, Box<dyn Error>> {
    const PAUSE: Duration = Duration::from_millis(500);
    let is_over = AtomicBool::new(false);
    let trade = async || {
        let mut client = login(port, user, password, &Access::Transaction.name(user)).await?;
        let mut traded = 0;
        while !is_over.load(Ordering::Relaxed) {
            let mut transaction = client.begin().await?;
            sqlx::query("SELECT pg_sleep(0.01)").execute(&mut *transaction).await?;
            transaction.commit().await?;
            sleep(Duration::from_millis(traded % 7)).await;
            traded += 1;
        }
        client.close().await.map(|()| traded)
    };
    let changing = async {
        sleep(PAUSE).await;
        let changed = change.await;
        sleep(PAUSE).await;
        is_over.store(true, Ordering::Relaxed);
        changed
    };
    let (changed, traded) = tokio::join!(changing, join_all(iter::repeat_with(trade).take(12)));
    let (changed, traded) = (changed?, traded.into_iter().collect::<Result<Vec<_>, sqlx::Error>>()?);
    assert!(traded.iter().all(|&count| count > 10), "transactions of each client, before and after the change: {traded:?}");
    Ok(changed)
}

async fn asks(port: NonZero<u16>, user: &str, password: &SecretString, name: &str, question: &str) -> Result<bool, sqlx::Error> {
    let mut client = login(port, user, password, name).await?;
    let answer = sqlx::query_scalar(AssertSqlSafe(question.to_owned())).fetch_one(&mut client).await?;
    client.close().await.map(|()| answer)
}

async fn withhold_challenge(listener: TcpListener, port: NonZero<u16>, meeting: Arc<Barrier>) -> io::Result<()> {
    let ((mut client, _), mut pooler) = (listener.accept().await?, TcpStream::connect((Ipv4Addr::LOCALHOST, port.get())).await?);
    let mut answer = Vec::new();
    for _ in ["the ways to sign in", "the challenge"] {
        client.write_all(&mem::take(&mut answer)).await?;
        let mut question = Vec::new();
        client.read_buf(&mut question).await?;
        pooler.write_all(&question).await?;
        pooler.read_buf(&mut answer).await?;
    }
    meeting.wait().await;
    meeting.wait().await;
    client.write_all(&answer).await?;
    copy_bidirectional(&mut client, &mut pooler).await.map(drop)
}

// --- [TESTS] ---------------------------------------------------------------------------

#[tokio::test]
async fn a_restart_under_load_is_a_pause_and_a_change_cut_at_any_step_goes_on_with_the_next() -> Result<(), Box<dyn Error>> {
    let own = started().await?;
    let database = format!("{:x<58}", "shop");
    let (server, password, pooler) = (own.server(), &own.password, beside(&own, "beside")?);
    let logins = served(&server, &RoleNames { writer: database.clone(), ..RoleNames::derived("shop") }).await?;
    let routes = to(&database, "postgres");
    pooler.run(&configured(logins, 4, routes.clone())?, PATIENCE).await?;
    assert_matches!(pooler.route(&to(&"x".repeat(59), "postgres"), PATIENCE).await, Err(PostgresError::Refused { .. }), "a name the console of PgBouncer cannot take");
    let mut listening = login(pooler.console.port, &database, password, &database).await?;
    sqlx::raw_sql("LISTEN changed").execute(&mut listening).await?;

    let restarting = async {
        let is_drained = pooler.route(&routes.clone().with_traffic(Traffic::Draining), PATIENCE).await?;
        let left = own.value::<i64>("postgres", SESSIONS).await?;
        own.docker.api().restart_container(&own.container(), None).await?;
        server.reload(&own.configuration).await?;
        let is_moved = pooler.route(&routes, PATIENCE).await?;
        for _ in 0..8 {
            pooler.follow(&PoolerChanges { databases: [database.clone()].into(), ..PoolerChanges::default() }, PATIENCE).await?;
            pooler.route(&routes.clone().with_traffic(Traffic::Draining), PATIENCE).await?;
            pooler.route(&routes, PATIENCE).await?;
        }
        Ok::<_, Box<dyn Error>>((is_drained, left, is_moved))
    };
    assert_eq!(Box::pin(trading(pooler.console.port, (&database, password), restarting)).await?, (true, 0, true), "drained in time, sessions left at the server that restarts, and served again");
    assert!(listening.ping().await.is_err(), "a session that listened learns that it ended");

    let elsewhere = to(&database, "elsewhere");
    let swept = sweep(Fault::CrashAfter, 1, async |point| {
        let (docker, _commands) = intercepted(&own.docker, point, |method, _| method != "GET" && method != "HEAD")?;
        let (port, _console) = wire::postgres(format!("127.0.0.1:{}", pooler.console.port), point).await?;
        let cut = Container { docker: &docker, name: "beside", .. }.pooler(port.try_into()?, password);
        let moving = async {
            cut.route(&elsewhere.clone().with_traffic(Traffic::Draining), PATIENCE).await?;
            cut.route(&elsewhere, PATIENCE).await
        };
        point.run(Box::pin(moving)).await.transpose()?;
        pooler.route(&routes, PATIENCE).await?;
        for access in Access::ALL {
            assert!(asks(pooler.console.port, &database, password, &access.name(&database), "SELECT current_database() LIKE 'shop%'").await?, "{access:?} after the next run, {point}");
        }
        Ok::<_, Box<dyn Error>>(())
    });
    Ok(swept.await.map(drop).map_err(|broken| broken.to_string())?)
}

#[tokio::test]
async fn routes_that_another_program_overtook_change_nothing_on_the_pooler() -> Result<(), Box<dyn Error>> {
    const OVERTAKING: &str = r#"flock /etc/pgbouncer sh -c ': >/tmp/held; sleep 2; routes=$(cat /etc/pgbouncer/routes.ini)
        printf "%s\n" "${routes%%\"id\":2*}\"id\":3${routes#*\"id\":2}" >/etc/pgbouncer/routes.ini'"#;
    let own = started().await?;
    let (logins, pooler) = (served(&own.server(), &RoleNames::derived("shop")).await?, beside(&own, "beside")?);
    let on = |id, host: &str| Routes { timeline: Some(Timeline { system: 1, id }), ..to("shop", host) };
    pooler.run(&configured(logins, 4, on(2, "postgres"))?, PATIENCE).await?;

    let container = own.docker.project.container_name("beside-pgbouncer");
    docker(&["exec", "--detach", "--user=root", &container, "sh", "-c", OVERTAKING], "")?;
    docker(&["exec", &container, "timeout", "60", "sh", "-c", "until test -e /tmp/held; do sleep 0.1; done"], "")?;
    assert_matches!(pooler.route(&on(2, "elsewhere"), PATIENCE).await, Err(PostgresError::Refused { .. }), "the routes of timeline 2, once those of timeline 3 are there");
    assert_eq!(pooler.observe().await?.routes.timeline, on(3, "postgres").timeline, "the timeline the pooler follows");
    pooler.route(&on(3, "postgres"), PATIENCE).await?;
    assert!(asks(pooler.console.port, "shop", &own.password, "shop~tx", "SELECT true").await?, "requests after the next run");
    Ok(())
}

#[tokio::test]
async fn poolers_share_the_connections_and_logins_of_one_server() -> Result<(), Box<dyn Error>> {
    let own = started().await?;
    let (server, password, logins) = (own.server(), &own.password, served(&own.server(), &RoleNames::derived("shop")).await?);
    own.execute("postgres", &["ALTER ROLE shop CONNECTION LIMIT 7"]).await?;
    let poolers @ [near, far] = [beside(&own, "near")?, beside(&own, "far")?];
    let [many, few] = [configured(logins.clone(), 6, to("shop", "postgres"))?, configured(logins, 1, to("shop", "postgres"))?];
    near.run(&many, PATIENCE).await?;
    far.run(&few, PATIENCE).await?;
    let fill = async |pooler: &Pooler<'_>| {
        let mut clients = join_all(iter::repeat_with(|| login(pooler.console.port, "shop", password, "shop~tx")).take(6)).await.into_iter().collect::<Result<Vec<_>, _>>()?;
        join_all(clients.iter_mut().map(|client| sqlx::raw_sql("BEGIN; SELECT pg_sleep(0.3); COMMIT").execute(client))).await.into_iter().try_for_each(|busy| busy.map(drop))
    };
    fill(&near).await?;
    Pooler::divide(&[(near, few.limits.clone()), (far, many.limits.clone())], PATIENCE, ready(Ok::<_, PostgresError>(()))).await?;
    fill(&far).await.map_err(|refused| format!("the sixth connection moved, and the server still counts those of the other machine: {refused}"))?;
    assert_eq!(near.observe().await?.limits, few.limits, "limits that replace all former ones");

    let follow = async |changes| Pooler::follow_all(&poolers, &server, changes, PATIENCE).await;
    let signs_in = async |pooler: &Pooler<'_>, user: &str, password: &SecretString| asks(pooler.console.port, user, password, "shop~tx", &format!("SELECT session_user = '{user}'")).await;
    let rotated = IssuedLogin { user: "shop_next", principal: Principal::Role("shop"), password, database: "shop" };
    assert_eq!(follow(server.issue(&rotated).await?).await?, BTreeSet::new(), "databases with a session that is still busy");
    let others = ["shop_third", "shop_fourth"].map(|user| IssuedLogin { user, ..rotated });
    let admitting = join_all(others.iter().map(async |other| near.follow(&server.issue(other).await?, PATIENCE).await)).await.into_iter().collect::<Result<Vec<_>, _>>()?;
    assert_eq!(admitting, vec![BTreeSet::new(); 2]);
    for user in ["shop", "shop_next", "shop_third", "shop_fourth"] {
        assert!(signs_in(&near, user, password).await?, "two programs admit a login each at the same time, and nobody loses one");
    }
    let users = far.observe().await?.limits.users;
    assert_eq!((users.len(), users.get("shop_next")), (3, users.get("shop")), "a login has the limits of its principal beside the two of the app");
    for user in ["shop_third", "shop_fourth"] {
        follow(server.remove_login(user, OpenTransactions::Await).await?).await?;
    }

    let (mut open, next) = (login(near.console.port, "shop_next", password, "shop~tx").await?, SecretString::from("next"));
    follow(server.retire_login("shop_next", "shop_next", Some(&next)).await?).await?;
    assert!(open.ping().await.is_err(), "a client of the former password");
    for pooler in &poolers {
        assert!(signs_in(pooler, "shop_next", &next).await?, "the next password");
    }
    follow(server.remove_login("shop_next", OpenTransactions::Await).await?).await?;
    for pooler in &poolers {
        assert_eq!(sqlstate(login(pooler.console.port, "shop_next", &next, "shop~tx").await)?.as_deref(), Some("08P01"), "a login that is gone");
    }

    let mut busy = login(near.console.port, "shop", password, "shop~tx").await?;
    sqlx::raw_sql("BEGIN").execute(&mut busy).await?;
    let renewed = PoolerChanges { databases: ["shop".to_owned()].into(), ..PoolerChanges::default() };
    assert_eq!(near.follow(&renewed, Duration::from_secs(1)).await?, renewed.databases, "a transaction that outlasts the wait");
    sqlx::raw_sql("COMMIT").execute(&mut busy).await?;
    assert_eq!(near.follow(&renewed, PATIENCE).await?, BTreeSet::new());
    Ok(())
}

#[tokio::test]
async fn a_client_in_the_middle_of_its_login_does_not_outlive_the_end_of_that_login() -> Result<(), Box<dyn Error>> {
    let own = started().await?;
    let (server, password, next, near) = (own.server(), &own.password, SecretString::from("next"), beside(&own, "beside")?);
    near.run(&configured(served(&server, &RoleNames::derived("shop")).await?, 4, to("shop", "postgres"))?, PATIENCE).await?;
    let poolers = [near, server.pooler().ok_or("no pooler beside the server")?];
    let (meeting, mut relays, mut entrances) = (Arc::new(Barrier::new(3)), JoinSet::new(), Vec::new());
    for (pooler, name) in iter::zip(&poolers, ["shop~tx", "shop"]) {
        let (listener, port) = (TcpListener::bind((Ipv4Addr::LOCALHOST, 0)).await?, pooler.console.port);
        entrances.push((NonZero::<u16>::try_from(listener.local_addr()?.port())?, name, login(port, "shop", password, name).await?));
        relays.spawn(withhold_challenge(listener, port, Arc::clone(&meeting)));
    }
    let ending = async {
        meeting.wait().await;
        let changes = server.retire_login("shop", "shop", Some(&next)).await?;
        let releasing = async {
            sleep(Duration::from_secs(1)).await;
            meeting.wait().await;
        };
        tokio::join!(Pooler::follow_all(&poolers, &server, changes, PATIENCE), releasing).0
    };
    let (entered, delayed) = tokio::join!(join_all(entrances.iter().map(|(port, name, _)| login(*port, "shop", password, name))), ending);
    assert_eq!(delayed?, BTreeSet::new(), "databases with a session that is still busy");
    for mut client in entrances.into_iter().map(|(.., seated)| seated).chain(entered.into_iter().flatten()) {
        assert!(client.ping().await.is_err(), "a client that proved the former password, before the change or right after it");
    }
    for (pooler, name) in iter::zip(&poolers, ["shop~tx", "shop"]) {
        assert!(asks(pooler.console.port, "shop", &next, name, "SELECT session_user = 'shop'").await?, "the next password, which nobody disconnects");
    }
    Ok(())
}

#[tokio::test]
async fn a_router_holds_requests_from_a_crash_to_the_promotion_and_during_a_switchover() -> Result<(), Box<dyn Error>> {
    let cluster = Cluster::start(one_server().await?, None).await?;
    let (writer, own, roles) = (cluster.instance("postgres")?, &cluster.own, RoleNames::derived("shop"));
    let (password, pooler) = (&own.password, beside(own, "beside")?);
    let logins = served(&writer, &roles).await?;
    writer.issue_router_login("router", password).await?;
    let system = own.value::<i64>("postgres", "SELECT system_identifier FROM pg_control_system()").await?.cast_unsigned();
    let (_, first) = cluster.address("postgres")?;
    let stale = configured(logins, 4, Routes::fixed(["shop"], &first.host, first.port))?;
    pooler.run(&stale, PATIENCE).await?;
    let members = cluster.addresses.iter().map(|(name, (_, address))| Ok((name.parse()?, MemberAddress { address: address.clone(), .. }))).collect::<Result<_, Box<dyn Error>>>()?;
    let databases = [("shop".to_owned(), Some(Duration::from_secs(10)))].into();
    let router = Router { system, timeline: 1, members, databases, user: "router".to_owned(), password: password.clone(), tls: Tls::Disabled };

    let (told, mut turns) = watch::channel(None);
    let pauses = Cell::new(0);
    let routing = router.run(&pooler, |turn| {
        let led = turn.ok().and_then(|turn| [Access::Session, Access::Reading].try_map(|access| Some(turn.routes.names.get(&access.name("shop"))?.traffic)));
        pauses.update(|pauses| pauses + u32::from(led.is_none_or(|[writing, _]| writing != Traffic::Open)));
        _ = told.send_replace(led);
    });
    let scenario = async {
        let mut leads = async |expected: [Traffic; 2]| timeout(PATIENCE, turns.wait_for(|led| *led == Some(expected))).await.map(|settled| settled.is_ok());
        let is_standby = async |access: Access| {
            let user = if access == Access::Reading { &roles.reader } else { &roles.writer };
            asks(pooler.console.port, user, password, &access.name("shop"), "SELECT pg_is_in_recovery()").await
        };
        assert!(leads([Traffic::Open; 2]).await?, "the router goes on");
        assert_eq!([is_standby(Access::Session).await?, is_standby(Access::Transaction).await?, is_standby(Access::Reading).await?], [false, false, true]);

        let before = pauses.get();
        for name in ["postgres", "second", "third"] {
            cluster.execute(name, &["SELECT pg_terminate_backend(pid) FROM pg_stat_activity WHERE usename = 'router'"]).await?;
        }
        sleep(Duration::from_secs(2)).await;
        assert_eq!(pauses.get(), before, "sessions of the router that end alone stop no request");

        cluster.kill(&["postgres"])?;
        assert!(leads([Traffic::Paused, Traffic::Open]).await?, "the router goes on");
        let asked = Instant::now();
        let promoting = async {
            sleep(Duration::from_secs(2)).await;
            cluster.execute("second", &["SELECT pg_promote()"]).await
        };
        let (waited, promoted) = tokio::join!(join_all(iter::repeat_with(|| is_standby(Access::Transaction)).take(8)), promoting);
        promoted?;
        let waited = waited.into_iter().collect::<Result<Vec<_>, _>>()?;
        assert_eq!((waited, asked.elapsed() > Duration::from_secs(2)), (vec![false; 8], true), "requests during the failover wait for the new writer and reach it");

        docker(&["start", &own.container()], "")?;
        eventually(async || Ok(cluster.execute("postgres", &["CREATE TABLE only_there ()"]).await)).await?;
        pooler.run(&stale, PATIENCE).await?;
        sleep(Duration::from_secs(2)).await;
        let is_new = "SELECT (pg_split_walfile_name(pg_walfile_name(pg_current_wal_lsn()))).timeline_id = 2";
        assert!(asks(pooler.console.port, "shop", password, "shop~tx", is_new).await?, "neither the former writer nor a deployment with its address takes requests back");
        cluster.kill(&["postgres"])?;

        let second = cluster.instance("second")?;
        let switching = async {
            let left = second.with_poolers_drained(PATIENCE, async |undrained| {
                let left = second.with_session("postgres", async |connection| Ok(sqlx::query_scalar::<_, i64>(SESSIONS).fetch_one(connection).await?));
                Ok::<_, PostgresError>((undrained, left.await?))
            });
            let left = left.await?;
            sleep(Duration::from_secs(2)).await;
            Ok::<_, Box<dyn Error>>(left)
        };
        assert_eq!(trading(pooler.console.port, ("shop", password), switching).await?, (Undrained::default(), 0), "every pooler let go of a writer that is about to stop, and it cost no transaction");
        Ok::<_, Box<dyn Error>>(())
    };
    tokio::select! {
        ended = routing => Err(format!("the router ended: {ended:?}").into()),
        passed = scenario => passed,
    }
}
