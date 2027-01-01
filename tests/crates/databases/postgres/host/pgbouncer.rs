use core::cell::Cell;
use core::sync::atomic::{AtomicBool, Ordering};
use core::{array, assert_matches, error::Error, iter, net::Ipv4Addr, num::NonZero, slice, time::Duration};
use std::collections::{BTreeMap, BTreeSet};
use std::{io, sync::Arc};

use futures::future::join_all;
use secrecy::SecretString;
use sqlx::{AssertSqlSafe, Connection, PgConnection};
use tokio::io::{AsyncReadExt, AsyncWriteExt, copy_bidirectional};
use tokio::net::{TcpListener, TcpStream};
use tokio::sync::{Barrier, watch};
use tokio::task::JoinSet;
use tokio::time::{Instant, sleep, timeout};
use url::Host;
use zirbana_docker_tests::docker;
use zirbana_faults::{Fault, sweep, wire};
use zirbana_postgres::connection::{Access, Tls};
use zirbana_postgres::databases::{Acquisition, Contents, DatabaseChange};
use zirbana_postgres::docker::{Container, Instance, MemberAddress, PoolerConfiguration, Router, Undrained};
use zirbana_postgres::installation::{ADMINISTRATOR, PORT, RoleNames};
use zirbana_postgres::pgbouncer::{Pooler, PoolerLimits, Routes, Traffic, UserLimits};
use zirbana_postgres::replication::Timeline;
use zirbana_postgres::roles::{IssuedLogin, Login, OpenTransactions, Principal, Service, ServiceLogin};
use zirbana_postgres::{DatabaseSpec, Demand, PostgresError, Server, ServerSpec};
use zirbana_postgres_tests::{OwnServer, eventually, image, login, sqlstate, stated};

use super::settings::serves;
use super::standbys::{Cluster, one_server};
use super::{interrupted, planned};

// --- [VALUES] --------------------------------------------------------------------------

const PATIENCE: Duration = Duration::from_mins(1);
const SESSIONS: &str = "SELECT count(*) FROM pg_stat_activity WHERE usename LIKE 'shop%'";

// --- [OPERATIONS] ----------------------------------------------------------------------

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
    let message = async |from: &mut TcpStream| {
        let mut message = Vec::with_capacity(1 << 12);
        from.read_buf(&mut message).await.map(|_| message)
    };
    let mut answer = Vec::new();
    for _ in ["the ways to sign in", "the challenge"] {
        client.write_all(&answer).await?;
        pooler.write_all(&message(&mut client).await?).await?;
        answer = message(&mut pooler).await?;
    }
    meeting.wait().await;
    meeting.wait().await;
    client.write_all(&answer).await?;
    copy_bidirectional(&mut client, &mut pooler).await.map(drop)
}

// --- [FIXTURES] ------------------------------------------------------------------------

fn to(database: &str, host: &str) -> Routes { Routes::fixed([database], &Host::Domain(host.to_owned()), PORT) }

async fn served(server: &Server<'_>, roles: &RoleNames, settings: &[(&str, &str)]) -> Result<BTreeMap<String, SecretString>, PostgresError> {
    let settings = stated(settings);
    let acquisition = Acquisition::Create(Contents { settings: &settings, .. });
    let databases = vec![DatabaseSpec { name: &roles.writer, roles, acquisition, demand: Demand { reserved_connections: 5, .. }, .. }];
    server.reconcile(&ServerSpec { databases, credentials: roles.iter().map(|role| (role, server.administrator.password)).collect(), .. }).await?;
    server.login_secrets(&roles.runtime()).await
}

fn configured(logins: BTreeMap<String, SecretString>, connections: u64, routes: Routes) -> PoolerConfiguration {
    let users = logins.keys().map(|login| (login.clone(), UserLimits { pool_size: connections, connections, clients: 100 })).collect();
    PoolerConfiguration { logins, limits: PoolerLimits { clients: 1_000, users }, routes, .. }
}

// --- [TESTS] ---------------------------------------------------------------------------

#[tokio::test]
async fn a_restart_under_load_is_a_pause_and_a_change_cut_at_any_step_goes_on_with_the_next() -> Result<(), Box<dyn Error>> {
    let [first, next] = [("off", "eu"), ("on", "us")].map(|(logged, region)| stated(&[("log_disconnections", logged), ("shop.region", region)]));
    let (own, database) = (OwnServer::with("postgres", first.clone()).await?, format!("{:x<58}", "shop"));
    let (server, password, pooler) = (own.server(), &own.password, own.beside("beside")?);
    let roles = RoleNames { writer: database.clone(), ..RoleNames::derived("shop") };
    let (logins, leading) = (served(&server, &roles, &[]).await?, Server { poolers: slice::from_ref(&pooler), ..*server });
    let routes = to(&database, "postgres");
    pooler.run(&configured(logins, 4, routes.clone()), pooler.spec(image("postgres")?)?, PATIENCE).await?;
    assert_matches!(pooler.route(&to(&"x".repeat(59), "postgres"), PATIENCE).await, Err(PostgresError::Refused { .. }), "a name the console of PgBouncer cannot take");
    let mut listening = login(pooler.console.port, &database, password, &database).await?;
    sqlx::raw_sql("LISTEN changed").execute(&mut listening).await?;

    let restarting = async {
        let is_drained = pooler.route(&routes.clone().with_traffic(Traffic::Draining), PATIENCE).await?;
        let left = own.value::<i64>("postgres", SESSIONS).await?;
        own.docker.api().restart_container(&own.container(), None).await?;
        server.reload(&own.configuration).await?;
        let is_moved = pooler.route(&routes, PATIENCE).await?;
        for minutes in 1..9 {
            served(&leading, &roles, &[("statement_timeout", format!("{minutes}min").as_str())]).await?;
            pooler.route(&routes.clone().with_traffic(Traffic::Draining), PATIENCE).await?;
            pooler.route(&routes, PATIENCE).await?;
        }
        Ok::<_, Box<dyn Error>>((is_drained, left, is_moved))
    };
    assert_eq!(Box::pin(trading(pooler.console.port, (&database, password), restarting)).await?, (true, 0, true), "drained in time, sessions left at the server that restarts, and served again");
    assert!(listening.ping().await.is_err(), "a session that listened learns that it ended");

    let elsewhere = to(&database, "elsewhere");
    let renew = async |settings: &BTreeMap<String, String>, when: &str| {
        server.reload(&own.configured(settings)).await?;
        server.container().server(leading).renew_sessions().await?;
        serves(&own, settings, when).await
    };
    server.reload(&own.configured(&next)).await?;
    served(&leading, &roles, &[("statement_timeout", "8min")]).await?;
    let logs = "SELECT current_setting('log_disconnections')::bool";
    assert!(
        asks(pooler.console.port, &database, password, &Access::Transaction.name(&database), logs).await?,
        "a pooled session keeps a setting from before the reload after an apply that names its pooler"
    );
    let swept = sweep(Fault::CrashAfter, 1, async |point| {
        renew(&first, "before the cut").await?;
        let (port, _console) = wire::postgres(format!("127.0.0.1:{}", pooler.console.port), point).await?;
        let port = NonZero::try_from(port)?;
        let changing = async |cut: Instance<'_>| {
            let beside = Container { name: "beside", ..cut.container() }.pooler(port, password);
            beside.route(&elsewhere.clone().with_traffic(Traffic::Draining), PATIENCE).await?;
            beside.route(&elsewhere, PATIENCE).await?;
            cut.reload(&own.configured(&next)).await?;
            cut.container().server(Server { poolers: slice::from_ref(&beside), ..*cut }).renew_sessions().await
        };
        interrupted(&server, point, changing).await?.transpose()?;
        pooler.route(&routes, PATIENCE).await?;
        sqlx::raw_sql("RELOAD").execute(&mut login(pooler.console.port, pooler.console.user, password, pooler.console.database).await?).await?;
        renew(&next, &format!("after the next run, {point}")).await?;
        for access in Access::ALL {
            let is_current = "SELECT current_database() LIKE 'shop%' AND current_setting('log_disconnections')::bool";
            assert!(asks(pooler.console.port, &database, password, &access.name(&database), is_current).await?, "{access:?} with the new settings after the next run, {point}");
        }
        Ok::<_, Box<dyn Error>>(())
    });
    Ok(swept.await.map_err(|broken| broken.to_string())?)
}

#[tokio::test]
async fn pooled_clients_take_a_new_value_between_transactions_also_when_the_console_is_lost() -> Result<(), Box<dyn Error>> {
    let (own, roles) = (OwnServer::start().await?, RoleNames::derived("store"));
    let (server, credentials, pooler) = (own.server(), roles.iter().map(|role| (role, &own.password)).collect::<BTreeMap<_, _>>(), own.beside("beside")?);
    let configuration = configured(served(&server, &roles, &[]).await?, 4, to("store", "postgres"));
    pooler.run(&configuration, pooler.spec(image("postgres")?)?, PATIENCE).await?;
    let limited = async |limit: &str, poolers: &[Pooler<'_>], drain| {
        let server = Server { poolers, drain, ..*server };
        let settings = stated(&[("statement_timeout", limit), ("temp_file_limit", "1GB")]);
        let database = DatabaseSpec { name: "store", roles: &roles, acquisition: Acquisition::Create(Contents { settings: &settings, .. }), .. };
        let spec = ServerSpec { databases: vec![database], credentials: credentials.clone(), .. };
        server.reconcile(&spec).await?;
        let plan = planned(&server, &spec).await?;
        let configured = plan.databases.values().filter(|database| matches!(database.changes[..], [DatabaseChange::Configure(_), DatabaseChange::RenewSessions]));
        Ok::<_, PostgresError>((plan.is_empty(), configured.count()))
    };
    assert_eq!(limited("1s", &[pooler], PATIENCE).await?, (true, 0), "a plan of the applied database");
    let mut client = login(pooler.console.port, "store", &own.password, "store~tx").await?;
    sqlx::raw_sql("BEGIN").execute(&mut client).await?;
    assert_eq!(limited("2s", &[pooler], Duration::from_secs(1)).await?, (false, 1), "databases whose settings alone are left while a pooled transaction keeps the former value");
    sqlx::raw_sql("COMMIT").execute(&mut client).await?;
    let shown = async |client: &mut PgConnection| sqlx::query_scalar::<_, String>("SHOW statement_timeout").fetch_one(client).await;
    assert_eq!(shown(&mut client).await?, "2s", "the next transaction of the same client");
    assert_eq!(limited("2s", &[pooler], PATIENCE).await?, (true, 0), "a plan after the drain");

    sqlx::raw_sql("BEGIN").execute(&mut client).await?;
    let point = Fault::LostReply.at(40);
    let (port, _console) = wire::postgres(format!("127.0.0.1:{}", pooler.console.port), &point).await?;
    let cut = Container { docker: &own.docker, name: "beside", .. }.pooler(port.try_into()?, &own.password);
    let releasing = async {
        point.reached().await;
        sqlx::raw_sql("COMMIT").execute(&mut client).await
    };
    let (renewed, released) = tokio::join!(limited("3s", slice::from_ref(&cut), PATIENCE), releasing);
    released?;
    assert_eq!(renewed?, (true, 0), "a plan once PgBouncer closed its former sessions, where the wait for that lost an answer");

    assert_eq!(shown(&mut client).await?, "3s", "a session that stays in the pool");
    limited("4s", &[], PATIENCE).await?;
    pooler.run(&PoolerConfiguration { renews_sessions: true, ..configuration }, pooler.spec(image("postgres")?)?, PATIENCE).await?;
    assert_eq!(shown(&mut client).await?, "4s", "the same client, once a pooler that nobody had told of the change is run again");
    Ok(())
}

#[tokio::test]
async fn routes_that_another_program_overtook_change_nothing_on_the_pooler() -> Result<(), Box<dyn Error>> {
    const OVERTAKING: &str = r#"flock /etc/pgbouncer sh -c ': >/tmp/held; sleep 2; routes=$(cat /etc/pgbouncer/routes.ini)
        printf "%s\n" "${routes%%\"id\":2*}\"id\":3${routes#*\"id\":2}" >/etc/pgbouncer/routes.ini'"#;
    let own = OwnServer::start().await?;
    let (logins, pooler) = (served(&own.server(), &RoleNames::derived("shop"), &[]).await?, own.beside("beside")?);
    let on = |id, host: &str| Routes { timeline: Some(Timeline { system: 1, id }), ..to("shop", host) };
    pooler.run(&configured(logins, 4, on(2, "postgres")), pooler.spec(image("postgres")?)?, PATIENCE).await?;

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
    let own = OwnServer::start().await?;
    let (server, password, roles) = (own.server(), &own.password, RoleNames::derived("shop"));
    let (logins, poolers) = (served(&server, &roles, &[]).await?, [own.beside("near")?, own.beside("far")?]);
    let configuration = configured(logins, 1, to("shop", "postgres"));
    for pooler in &poolers {
        pooler.run(&configuration, pooler.spec(image("postgres")?)?, PATIENCE).await?;
    }
    let divided = async |consumers: [&BTreeSet<&str>; 2], machines| {
        let poolers = array::from_fn::<_, 2, _>(|index| Pooler { consumers: Some(consumers[index]), ..poolers[index] });
        let databases = vec![DatabaseSpec { name: "shop", roles: &roles, demand: Demand { poolers: machines, .. }, .. }];
        let spec = ServerSpec { databases, credentials: roles.iter().map(|role| (role, password)).collect(), other_sessions: 80, .. };
        let server = Server { poolers: &poolers, ..*server };
        let plan = planned(&server, &spec).await?;
        server.apply(&plan).await.into_values().try_for_each(Err)?;
        Ok::<_, Box<dyn Error>>(usize::try_from(plan.limits.pooled["shop"])?)
    };
    let fill = async |pooler: &Pooler<'_>, count| {
        let mut clients = join_all(iter::repeat_with(|| login(pooler.console.port, "shop", password, "shop~tx")).take(count)).await.into_iter().collect::<Result<Vec<_>, _>>()?;
        join_all(clients.iter_mut().map(|client| sqlx::raw_sql("BEGIN; SELECT pg_sleep(0.3); COMMIT").execute(client))).await.into_iter().try_for_each(|busy| busy.map(drop))
    };
    let ([near, far], [nobody, shop]) = (&poolers, [BTreeSet::new(), BTreeSet::from(["shop"])]);
    fill(near, divided([&shop, &nobody], 1).await?).await?;
    fill(far, divided([&nobody, &shop], 1).await?).await.map_err(|refused| format!("all connections moved, and the server still counts those of the other machine: {refused}"))?;
    assert_eq!(near.observe().await?.limits.users, BTreeMap::new(), "limits of a program that left the machine");
    divided([&shop, &shop], 2).await?;

    let server = Server { poolers: &poolers, ..*server };
    let signs_in = async |pooler: &Pooler<'_>, user: &str, password: &SecretString| asks(pooler.console.port, user, password, "shop~tx", &format!("SELECT session_user = '{user}'")).await;
    let rotated = IssuedLogin { user: "shop_next", principal: Principal::Role("shop"), password, database: "shop" };
    server.issue(&rotated).await?;
    let (others, beside) = (["shop_third", "shop_fourth"].map(|user| IssuedLogin { user, ..rotated }), Server { poolers: slice::from_ref(near), ..server });
    join_all(others.iter().map(|other| beside.issue(other))).await.into_iter().collect::<Result<(), _>>()?;
    for user in ["shop", "shop_next", "shop_third", "shop_fourth"] {
        assert!(signs_in(near, user, password).await?, "two programs admit a login each at the same time, and nobody loses one");
    }
    own.execute(ADMINISTRATOR, &["ALTER ROLE shop SET work_mem = '7MB'"]).await?;
    assert_matches!(Server { poolers: &[own.beside("absent")?], ..server }.issue(&rotated).await, Err(_), "a login whose pooler does not exist");
    server.issue(&rotated).await?;
    assert!(
        asks(near.console.port, "shop_next", password, "shop~tx", "SELECT current_setting('work_mem') = '7MB'").await?,
        "a pooled session keeps the former memory of its role, whose change no pooler had learned"
    );
    let users = far.observe().await?.limits.users;
    assert_eq!((users.len(), users.get("shop_next")), (3, users.get("shop")), "a login has the limits of its principal beside the two of the app");
    for user in ["shop_third", "shop_fourth"] {
        server.remove_login(user, OpenTransactions::Await).await?;
    }

    let (mut open, next) = (login(near.console.port, "shop_next", password, "shop~tx").await?, SecretString::from("next"));
    server.retire_login("shop_next", "shop_next", Some(&next)).await?;
    assert!(open.ping().await.is_err(), "a client of the former password");
    for pooler in &poolers {
        assert!(signs_in(pooler, "shop_next", &next).await?, "the next password");
    }
    server.remove_login("shop_next", OpenTransactions::Await).await?;
    for pooler in &poolers {
        assert_eq!(sqlstate(login(pooler.console.port, "shop_next", &next, "shop~tx").await)?.as_deref(), Some("08P01"), "a login that is gone");
    }
    Ok(())
}

#[tokio::test]
async fn a_client_in_the_middle_of_its_login_does_not_outlive_the_end_of_that_login() -> Result<(), Box<dyn Error>> {
    let own = OwnServer::start().await?;
    let (server, password, next, poolers) = (own.server(), &own.password, SecretString::from("next"), [own.beside("near")?, own.beside("far")?]);
    let configuration = configured(served(&server, &RoleNames::derived("shop"), &[]).await?, 4, to("shop", "postgres"));
    for pooler in &poolers {
        pooler.run(&configuration, pooler.spec(image("postgres")?)?, PATIENCE).await?;
    }
    let (meeting, mut relays, mut entrances) = (Arc::new(Barrier::new(3)), JoinSet::new(), Vec::new());
    for (pooler, name) in iter::zip(&poolers, ["shop~tx", "shop"]) {
        let (listener, port) = (TcpListener::bind((Ipv4Addr::LOCALHOST, 0)).await?, pooler.console.port);
        entrances.push((NonZero::<u16>::try_from(listener.local_addr()?.port())?, name, login(port, "shop", password, name).await?));
        relays.spawn(withhold_challenge(listener, port, Arc::clone(&meeting)));
    }
    let leading = Server { poolers: &poolers, ..*server };
    let ending = async {
        timeout(PATIENCE, meeting.wait()).await?;
        let releasing = async {
            sleep(Duration::from_secs(1)).await;
            meeting.wait().await;
        };
        Ok::<_, Box<dyn Error>>(tokio::join!(leading.retire_login("shop", "shop", Some(&next)), releasing).0?)
    };
    let (entered, retired) = tokio::join!(join_all(entrances.iter().map(|(port, name, _)| login(*port, "shop", password, name))), ending);
    retired?;
    let entered = entered.into_iter().collect::<Result<Vec<_>, _>>()?;
    for mut client in entrances.into_iter().map(|(.., seated)| seated).chain(entered) {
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
    let (password, pooler) = (&own.password, own.beside("beside")?);
    let logins = served(&writer, &roles, &[]).await?;
    writer.issue_service_login(ServiceLogin { service: Service::Routing, login: Login { user: "router", password } }).await?;
    let system = own.value::<i64>("postgres", "SELECT system_identifier FROM pg_control_system()").await?.cast_unsigned();
    let (_, first) = cluster.address("postgres")?;
    let stale = configured(logins, 4, Routes::fixed(["shop"], &first.host, first.port));
    pooler.run(&stale, pooler.spec(image("postgres")?)?, PATIENCE).await?;
    let members = cluster.addresses.iter().map(|(name, (_, address))| Ok((name.parse()?, MemberAddress { address: address.clone(), .. }))).collect::<Result<_, Box<dyn Error>>>()?;
    let databases = [("shop".to_owned(), Some(Duration::from_secs(10)))].into();
    let router = Router { timeline: Timeline { system, id: 1 }, members, databases, user: "router".to_owned(), password: password.clone(), tls: Tls::Disabled };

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
        pooler.run(&stale, pooler.spec(image("postgres")?)?, PATIENCE).await?;
        sleep(Duration::from_secs(2)).await;
        let is_new = "SELECT (pg_split_walfile_name(pg_walfile_name(pg_current_wal_lsn()))).timeline_id = 2";
        assert!(asks(pooler.console.port, "shop", password, "shop~tx", is_new).await?, "neither the former writer nor a deployment with its address takes requests back");
        cluster.kill(&["postgres"])?;

        let second = cluster.instance("second")?;
        let switching = async {
            let left = second.with_poolers_drained(PATIENCE, async |undrained| {
                let left = second.with_cluster("postgres", async |connection| Ok(sqlx::query_scalar::<_, i64>(SESSIONS).fetch_one(connection).await?));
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
