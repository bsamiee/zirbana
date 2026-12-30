use core::cell::Cell;
use core::sync::atomic::{AtomicBool, Ordering};
use core::{error::Error, future::ready, iter, net::Ipv4Addr, num::NonZero, time::Duration};
use std::collections::{BTreeMap, BTreeSet};

use futures::future::join_all;
use secrecy::SecretString;
use sqlx::{AssertSqlSafe, Connection};
use tempfile::TempDir;
use tokio::net::TcpListener;
use tokio::sync::watch;
use tokio::time::{Instant, sleep, timeout};
use url::Host;
use zirbana_docker::{Docker, Host as DockerHost};
use zirbana_docker_tests::docker;
use zirbana_faults::{Fault, sweep, wire};
use zirbana_postgres::connection::{Access, Tls};
use zirbana_postgres::docker::{MemberAddress, Pooler, PoolerConfiguration, Router, Undrained};
use zirbana_postgres::installation::{PORT, RoleNames};
use zirbana_postgres::pgbouncer::{PoolerLimits, Routes, Timeline, Traffic, UserLimits};
use zirbana_postgres::roles::{IssuedLogin, PoolerChanges};
use zirbana_postgres::{DatabaseSpec, Demand, PostgresError, Server, ServerSpec};
use zirbana_postgres_tests::{OwnServer, image, login, sqlstate};

use super::standbys::{Cluster, one_server, port_of};

// --- [VALUES] --------------------------------------------------------------------------

const PATIENCE: Duration = Duration::from_secs(60);

// --- [FIXTURES] ------------------------------------------------------------------------

async fn free_port() -> Result<NonZero<u16>, Box<dyn Error>> { Ok(port_of(&TcpListener::bind((Ipv4Addr::LOCALHOST, 0)).await?)?) }

fn roles_of(database: &str) -> RoleNames { RoleNames { writer: database.to_owned(), ..RoleNames::derived("shop") } }

async fn served(server: &Server<'_>, roles: &RoleNames, password: &SecretString) -> Result<BTreeMap<String, SecretString>, PostgresError> {
    let (extensions, settings) = (BTreeMap::new(), BTreeMap::new());
    let database = DatabaseSpec { name: &roles.writer, roles, extensions: &extensions, settings: &settings, schema: None, demand: Demand { reserved_connections: 5, .. }, .. };
    let credentials = roles.iter().map(|role| (role.to_owned(), password)).collect();
    server.reconcile(&ServerSpec { databases: &[database], credentials: &credentials, .. }).await.map(drop)?;
    server.login_secrets(&roles.runtime()).await
}

fn configured(logins: BTreeMap<String, SecretString>, connections: u64, routes: Routes) -> Result<PoolerConfiguration, Box<dyn Error>> {
    let users = logins.keys().map(|login| (login.clone(), UserLimits { pool_size: connections, connections, clients: 100 })).collect();
    Ok(PoolerConfiguration { image: image("postgres")?, logins, limits: PoolerLimits { clients: 1_000, users }, routes, .. })
}

async fn trade(port: NonZero<u16>, (user, password): (&str, &SecretString), database: &str, is_over: &AtomicBool) -> Result<u64, sqlx::Error> {
    let mut client = login(port, user, password, &Access::Transaction.name(database)).await?;
    let mut traded = 0;
    while !is_over.load(Ordering::Relaxed) {
        let mut transaction = client.begin().await?;
        sqlx::query("SELECT pg_sleep(0.01)").execute(&mut *transaction).await?;
        transaction.commit().await?;
        sleep(Duration::from_millis(traded % 7)).await;
        traded += 1;
    }
    client.close().await.map(|()| traded)
}

async fn asks(port: NonZero<u16>, user: &str, password: &SecretString, name: &str, question: &str) -> Result<bool, sqlx::Error> {
    let mut client = login(port, user, password, name).await?;
    let answer = sqlx::query_scalar(AssertSqlSafe(question.to_owned())).fetch_one(&mut client).await?;
    client.close().await.map(|()| answer)
}

// --- [TESTS] ---------------------------------------------------------------------------

#[tokio::test]
async fn a_restart_under_load_is_a_pause_and_a_change_cut_at_any_step_goes_on_with_the_next() -> Result<(), Box<dyn Error>> {
    let own = OwnServer::start(image("postgres")?, &BTreeMap::new()).await?;
    let (server, roles) = (own.server(), roles_of(&format!("{:x<58}", "shop")));
    let (database, password) = (roles.writer.as_str(), &own.password);
    let logins = served(&server, &roles, password).await?;
    let routes = Routes::fixed([database], &Host::Domain("postgres".to_owned()), PORT);
    let pooler = Pooler { docker: &own.docker, project: &own.project, name: "beside", port: free_port().await?, password };
    pooler.run(&configured(logins.clone(), 4, routes.clone())?, PATIENCE).await?;

    let too_long = Routes::fixed(["x".repeat(59)], &Host::Domain("postgres".to_owned()), PORT);
    assert!(pooler.route(&too_long, PATIENCE).await.is_err(), "a name the console of PgBouncer cannot take");
    let mut listening = login(pooler.port, database, password, &Access::Session.name(database)).await?;
    sqlx::raw_sql("LISTEN changed").execute(&mut listening).await?;
    let is_over = AtomicBool::new(false);
    let restarting = async {
        sleep(Duration::from_millis(500)).await;
        let is_drained = pooler.route(&routes.clone().with_traffic(Traffic::Draining), PATIENCE).await?;
        let left =
            server.with_session("postgres", async |connection| Ok(sqlx::query_scalar::<_, i64>("SELECT count(*) FROM pg_stat_activity WHERE usename LIKE 'shop%'").fetch_one(connection).await?));
        let left = left.await?;
        own.docker.api().restart_container(&own.container(), None).await?;
        server.reload(&own.configuration(&BTreeMap::new())).await?;
        let is_moved = pooler.route(&routes, PATIENCE).await?;
        for _ in 0..8 {
            pooler.follow(&PoolerChanges { databases: [database.to_owned()].into(), ..PoolerChanges::default() }, PATIENCE).await?;
            pooler.route(&routes.clone().with_traffic(Traffic::Draining), PATIENCE).await?;
            pooler.route(&routes, PATIENCE).await?;
        }
        sleep(Duration::from_millis(500)).await;
        is_over.store(true, Ordering::Relaxed);
        Ok::<_, Box<dyn Error>>((is_drained, left, is_moved))
    };
    let trading = iter::repeat_with(|| trade(pooler.port, (database, password), database, &is_over)).take(12);
    let (restarted, traded) = tokio::join!(restarting, join_all(trading));
    assert_eq!(restarted?, (true, 0, true), "drained in time, sessions left at the server that restarts, and served again");
    let traded = traded.into_iter().collect::<Result<Vec<_>, _>>()?;
    assert!(traded.iter().all(|&count| count > 10), "transactions of each client before and after the restart, and over pauses that cut off connections under way: {traded:?}");
    assert!(listening.ping().await.is_err(), "a session that listened learns that it ended");

    let (DockerHost::Socket(api) | DockerHost::VirtualMachine(api)) = own.docker.host() else { return Err("Docker has no local socket".into()) };
    let elsewhere = Routes::fixed([database], &Host::Domain("elsewhere".to_owned()), PORT);
    let swept = sweep(Fault::CrashAfter, 1, async |point| {
        let folder = TempDir::new_in("/tmp")?;
        let socket = folder.path().join("docker.sock");
        let _api = wire::http(&socket, api, point, |method, _| !method.is_safe())?;
        let (port, _console) = wire::postgres(format!("127.0.0.1:{}", pooler.port), point).await?;
        let docker = Docker::connect(DockerHost::socket(&socket))?;
        let cut = Pooler { docker: &docker, port: port.try_into()?, ..pooler };
        let moving = async {
            cut.route(&elsewhere.clone().with_traffic(Traffic::Draining), PATIENCE).await?;
            cut.route(&elsewhere, PATIENCE).await
        };
        point.run(Box::pin(moving)).await.transpose()?;
        pooler.route(&routes, PATIENCE).await?;
        for access in Access::ALL {
            assert!(asks(pooler.port, database, password, &access.name(database), "SELECT current_database() LIKE 'shop%'").await?, "{access:?} after the next run, {point}");
        }
        Ok::<_, Box<dyn Error>>(())
    });
    Ok(swept.await.map(drop).map_err(|broken| broken.to_string())?)
}

#[tokio::test]
async fn routes_that_another_program_overtook_change_nothing_on_the_pooler() -> Result<(), Box<dyn Error>> {
    const OVERTAKING: &str = r#"flock /etc/pgbouncer sh -c ': >/tmp/held; sleep 2; routes=$(cat /etc/pgbouncer/routes.ini)
        printf "%s\n" "${routes%%\"id\":2*}\"id\":3${routes#*\"id\":2}" >/etc/pgbouncer/routes.ini'"#;
    let own = OwnServer::start(image("postgres")?, &BTreeMap::new()).await?;
    let (server, roles, password) = (own.server(), RoleNames::derived("shop"), &own.password);
    let logins = served(&server, &roles, password).await?;
    let on = |id, host: &str| Routes { timeline: Some(Timeline { system: 1, id }), ..Routes::fixed(["shop"], &Host::Domain(host.to_owned()), PORT) };
    let pooler = Pooler { docker: &own.docker, project: &own.project, name: "beside", port: free_port().await?, password };
    pooler.run(&configured(logins, 4, on(2, "postgres"))?, PATIENCE).await?;

    let container = own.project.container_name("beside-pgbouncer");
    docker(&["exec", "--detach", "--user=root", &container, "sh", "-c", OVERTAKING], "")?;
    docker(&["exec", &container, "timeout", "60", "sh", "-c", "until test -e /tmp/held; do sleep 0.1; done"], "")?;
    let overtaken = pooler.route(&on(2, "elsewhere"), PATIENCE).await;
    assert!(overtaken.is_err(), "{overtaken:?} with the routes of timeline 2, once those of timeline 3 are there");
    assert_eq!(pooler.observe().await?.routes.timeline, on(3, "postgres").timeline, "the timeline the pooler follows");
    pooler.route(&on(3, "postgres"), PATIENCE).await?;
    assert!(asks(pooler.port, "shop", password, "shop~tx", "SELECT true").await?, "requests after the next run");
    Ok(())
}

#[tokio::test]
async fn poolers_share_the_connections_and_logins_of_one_server() -> Result<(), Box<dyn Error>> {
    let own = OwnServer::start(image("postgres")?, &BTreeMap::new()).await?;
    let (server, roles, password) = (own.server(), RoleNames::derived("shop"), &own.password);
    let logins = served(&server, &roles, password).await?;
    server.with_session("postgres", async |connection| Ok(sqlx::raw_sql("ALTER ROLE shop CONNECTION LIMIT 7").execute(connection).await.map(drop)?)).await?;
    let routes = Routes::fixed(["shop"], &Host::Domain("postgres".to_owned()), PORT);
    let [near, far] = [("near", free_port().await?), ("far", free_port().await?)].map(|(name, port)| Pooler { docker: &own.docker, project: &own.project, name, port, password });
    let [many, few] = [configured(logins.clone(), 6, routes.clone())?, configured(logins, 1, routes)?];
    near.run(&many, PATIENCE).await?;
    far.run(&few, PATIENCE).await?;
    let fill = async |pooler: &Pooler<'_>| {
        let mut clients = join_all(iter::repeat_with(|| login(pooler.port, "shop", password, "shop~tx")).take(6)).await.into_iter().collect::<Result<Vec<_>, _>>()?;
        join_all(clients.iter_mut().map(|client| sqlx::raw_sql("BEGIN; SELECT pg_sleep(0.3); COMMIT").execute(client))).await.into_iter().try_for_each(|busy| busy.map(drop))
    };
    fill(&near).await?;
    Pooler::divide(&[(near, few.limits.clone()), (far, many.limits.clone())], PATIENCE, ready(Ok::<_, PostgresError>(()))).await?;
    fill(&far).await.map_err(|refused| format!("the sixth connection moved, and the server still counts those of the other machine: {refused}"))?;

    assert_eq!(near.observe().await?.limits, few.limits, "limits that replace all former ones");

    let poolers = [near, far];
    let follow = async |changes| Pooler::follow_all(&poolers, &server, changes, PATIENCE).await;
    let rotated = IssuedLogin { user: "shop_next", principal: "shop", password, database: "shop", .. };
    assert_eq!(follow(server.issue(&rotated).await?).await?, BTreeSet::new(), "databases with a session that is still busy");
    for pooler in &poolers {
        assert!(asks(pooler.port, "shop_next", password, "shop~tx", "SELECT session_user = 'shop_next'").await?);
        let users = pooler.observe().await?.limits.users;
        assert_eq!((users.len(), users.get("shop_next")), (3, users.get("shop")), "a login has the limits of its principal beside the two of the app");
    }
    let others = ["shop_third", "shop_fourth"].map(|user| IssuedLogin { user, ..rotated });
    let admitting = join_all(others.iter().map(async |other| near.follow(&server.issue(other).await?, PATIENCE).await)).await.into_iter().collect::<Result<Vec<_>, _>>()?;
    assert_eq!(admitting, vec![BTreeSet::new(); 2]);
    for user in ["shop", "shop_next", "shop_third", "shop_fourth"] {
        assert!(asks(near.port, user, password, "shop~tx", &format!("SELECT session_user = '{user}'")).await?, "two programs admit a login each at the same time, and nobody loses one");
    }
    for user in ["shop_third", "shop_fourth"] {
        follow(server.remove_login(user).await?).await?;
    }
    let (mut open, next) = (login(near.port, "shop_next", password, "shop~tx").await?, SecretString::from("next"));
    follow(server.retire_login("shop_next", Some(&next)).await?).await?;
    assert!(open.ping().await.is_err(), "a client of the former password");
    for pooler in &poolers {
        assert!(asks(pooler.port, "shop_next", &next, "shop~tx", "SELECT session_user = 'shop_next'").await?, "the next password");
    }
    follow(server.remove_login("shop_next").await?).await?;
    for pooler in &poolers {
        assert_eq!(sqlstate(login(pooler.port, "shop_next", &next, "shop~tx").await)?.as_deref(), Some("08P01"), "a login that is gone");
        let state = pooler.observe().await?;
        assert_eq!((state.logins.contains("shop_next"), state.limits.users.len()), (false, 2));
    }

    let mut busy = login(near.port, "shop", password, "shop~tx").await?;
    sqlx::raw_sql("BEGIN").execute(&mut busy).await?;
    let renewed = PoolerChanges { databases: ["shop".to_owned()].into(), ..PoolerChanges::default() };
    assert_eq!(near.follow(&renewed, Duration::from_secs(1)).await?, renewed.databases, "a transaction that outlasts the wait");
    sqlx::raw_sql("COMMIT").execute(&mut busy).await?;
    assert_eq!(near.follow(&renewed, PATIENCE).await?, BTreeSet::new());
    Ok(())
}

#[tokio::test]
async fn a_router_holds_requests_from_a_crash_to_the_promotion_and_during_a_switchover() -> Result<(), Box<dyn Error>> {
    let cluster = Cluster::start(one_server().await?, None).await?;
    let (writer, password, roles) = (cluster.instance("postgres"), &cluster.own.password, RoleNames::derived("shop"));
    let logins = served(&writer, &roles, password).await?;
    writer.issue_router_login("router", password).await?;
    let system =
        writer.with_session("postgres", async |connection| Ok(sqlx::query_scalar::<_, i64>("SELECT system_identifier FROM pg_control_system()").fetch_one(connection).await?.cast_unsigned())).await?;
    let first = &cluster.addresses["postgres"].1;
    let pooler = Pooler { docker: &cluster.own.docker, project: &cluster.own.project, name: "beside", port: free_port().await?, password };
    pooler.run(&configured(logins.clone(), 4, Routes::fixed(["shop"], &first.host, first.port))?, PATIENCE).await?;
    let members = cluster.addresses.iter().map(|(name, (_, address))| Ok((name.parse()?, MemberAddress { address: address.clone(), .. }))).collect::<Result<_, Box<dyn Error>>>()?;
    let databases = [("shop".to_owned(), Some(Duration::from_secs(10)))].into();
    let router = Router { system, timeline: 1, members, databases, user: "router".to_owned(), password: password.clone(), tls: Tls::Disabled };

    let (told, mut turns) = watch::channel(None);
    let pauses = Cell::new(0);
    let routing = router.run(&pooler, |turn| {
        let routes = turn.ok().and_then(|turn| turn.routes.databases.get("shop").cloned());
        pauses.update(|pauses| pauses + u32::from(routes.as_ref().is_none_or(|routes| routes.session.traffic != Traffic::Open)));
        drop(told.send_replace(routes));
    });
    let scenario = async {
        let mut leads = async |[write, read]: [Traffic; 2]| {
            let settled = turns.wait_for(|routes| routes.as_ref().is_some_and(|routes| [routes.session.traffic, routes.reading.traffic] == [write, read]));
            timeout(PATIENCE, settled).await.map(|settled| settled.is_ok())
        };
        leads([Traffic::Open; 2]).await?;
        let is_standby = async |access: Access| {
            let user = if access == Access::Reading { &roles.reader } else { &roles.writer };
            asks(pooler.port, user, password, &access.name("shop"), "SELECT pg_is_in_recovery()").await
        };
        assert_eq!((is_standby(Access::Session).await?, is_standby(Access::Transaction).await?, is_standby(Access::Reading).await?), (false, false, true));

        let before = pauses.get();
        for name in ["postgres", "second", "third"] {
            cluster.execute(name, &["SELECT pg_terminate_backend(pid) FROM pg_stat_activity WHERE usename = 'router'"]).await?;
        }
        sleep(Duration::from_secs(2)).await;
        assert_eq!(pauses.get(), before, "sessions of the router that end alone stop no request");

        cluster.kill(&["postgres"])?;
        leads([Traffic::Paused, Traffic::Open]).await?;
        let asked = Instant::now();
        let promoting = async {
            sleep(Duration::from_secs(2)).await;
            cluster.execute("second", &["SELECT pg_promote()"]).await
        };
        let (waited, promoted) = tokio::join!(join_all(iter::repeat_with(|| is_standby(Access::Transaction)).take(8)), promoting);
        promoted?;
        let waited = waited.into_iter().collect::<Result<Vec<_>, _>>()?;
        assert_eq!((waited, asked.elapsed() > Duration::from_secs(2)), (vec![false; 8], true), "requests during the failover wait for the new writer and reach it");

        docker(&["start", &cluster.own.container()], "")?;
        let returning = async {
            while cluster.execute("postgres", &["CREATE TABLE only_there ()"]).await.is_err() {
                sleep(Duration::from_millis(100)).await;
            }
        };
        timeout(PATIENCE, returning).await?;
        let is_new = "SELECT (pg_split_walfile_name(pg_walfile_name(pg_current_wal_lsn()))).timeline_id = 2";
        let stale = configured(logins.clone(), 4, Routes::fixed(["shop"], &first.host, first.port))?;
        pooler.run(&stale, PATIENCE).await?;
        sleep(Duration::from_secs(2)).await;
        assert!(asks(pooler.port, "shop", password, "shop~tx", is_new).await?, "neither the former writer nor a deployment with its address takes requests back");

        let alone = Pooler { name: "alone", port: free_port().await?, ..pooler };
        alone.run(&stale, PATIENCE).await?;
        let former = Router { timeline: 2, members: [("postgres".parse()?, MemberAddress { address: first.clone(), .. })].into(), ..router.clone() };
        let (told, mut turns) = watch::channel(None);
        let meeting = former.run(&alone, |turn| _ = told.send_replace(turn.ok().and_then(|turn| Some(turn.routes.databases.get("shop")?.session.traffic))));
        let met = tokio::select! {
            ended = meeting => return Err(format!("the router ended: {ended:?}").into()),
            met = timeout(PATIENCE, turns.wait_for(Option::is_some)) => *met??,
        };
        assert_eq!(met, Some(Traffic::Paused), "a new router that meets the former writer alone knows the timeline of the record");
        cluster.kill(&["postgres"])?;

        let is_over = AtomicBool::new(false);
        let switching = async {
            sleep(Duration::from_millis(500)).await;
            let sessions = "SELECT count(*) FROM pg_stat_activity WHERE usename LIKE 'shop%'";
            let second = cluster.instance("second");
            let left = second.with_poolers_drained(PATIENCE, async |undrained| {
                let left = second.with_session("postgres", async |connection| Ok(sqlx::query_scalar::<_, i64>(sessions).fetch_one(connection).await?));
                Ok::<_, PostgresError>((undrained, left.await?))
            });
            let left = left.await?;
            sleep(Duration::from_secs(2)).await;
            is_over.store(true, Ordering::Relaxed);
            Ok::<_, PostgresError>(left)
        };
        let trading = iter::repeat_with(|| trade(pooler.port, ("shop", password), "shop", &is_over)).take(8);
        let (left, traded) = tokio::join!(switching, join_all(trading));
        assert_eq!(left?, (Undrained::default(), 0), "every pooler let go of a writer that is about to stop");
        let traded = traded.into_iter().collect::<Result<Vec<_>, _>>()?;
        assert!(traded.iter().all(|&count| count > 10), "a switchover that is given up costs no transaction");
        Ok::<_, Box<dyn Error>>(())
    };
    tokio::select! {
        ended = routing => Err(format!("the router ended: {ended:?}").into()),
        passed = scenario => passed,
    }
}
