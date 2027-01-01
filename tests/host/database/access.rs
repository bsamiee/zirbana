use core::{array, slice};
use std::collections::{BTreeMap, BTreeSet};
use std::process::Stdio;

use aws_sdk_s3::types::LifecycleExpiration;
use itertools::{Itertools, iproduct};
use rstest::rstest;
use sqlx::postgres::PgConnectOptions;
use sqlx::{AssertSqlSafe, Connection, PgConnection};
use tokio::io::AsyncWriteExt;
use zirbana::decoding::read;
use zirbana_accounts::aws_sdk::policies::{Effect, Policy, Statement};
use zirbana_accounts_tests::Outcome;
use zirbana_declarations::{App, Binding, Local, Override, ResourceKind, SelfHostedService, Unnamed, app, bucket, cache, image, instance, local, override_, postgres, queue, receive};
use zirbana_deployment::state::logins::PasswordLogin;
use zirbana_postgres::installation::{POOLER_PORT, PORT};
use zirbana_postgres_tests::{login, sqlstate};

use crate::support::checkout::Checkout;
use crate::support::programs::tenant;
use crate::support::services::{credential, database_server, recorded_port};
use crate::support::stores::{self, Answer, Bucket, Tenant, call, holding};
use crate::support::{BUSYBOX, Invocation, succeeded};

// --- [TYPES] ---------------------------------------------------------------------------

struct Connections(BTreeMap<String, String>);

impl Connections {
    async fn of(trial: &Checkout, apps: &[App]) -> Outcome<Self> {
        let mut variables = BTreeMap::new();
        for app in apps {
            let printed = trial.engine(&["exec", &app.address(), "--", "node", "--print", "JSON.stringify(process.env)"]).text().await?;
            let own = read::<BTreeMap<String, String>>(printed.as_bytes())?;
            variables.extend(own.into_iter().map(|(variable, value)| (format!("{} {variable}", app.address()), value)));
        }
        Ok(Self(variables))
    }

    fn login(&self, app: &str, variable: &str) -> Outcome<PgConnectOptions> {
        let url = self.0.get(&format!("app:{app} ZIRBANA_{variable}")).ok_or_else(|| format!("{app} has no {variable}: {:?}", self.0.keys()))?;
        Ok(url.parse()?)
    }
}

// --- [OPERATIONS] ----------------------------------------------------------------------

async fn answer(login: &PgConnectOptions, statement: &str) -> Outcome<String> {
    let answered = async { sqlx::query_scalar::<_, String>(AssertSqlSafe(statement)).fetch_all(&mut PgConnection::connect_with(login).await?).await };
    match answered.await {
        Err(sqlx::Error::Database(refusal)) => Ok(refusal.code().ok_or("PostgreSQL refused without a SQLSTATE")?.into_owned()),
        rows => Ok(rows?.join(" ")),
    }
}

// --- [FIXTURES] ------------------------------------------------------------------------

fn sharing(engines: &[SelfHostedService]) -> Local {
    let servers = [(ResourceKind::Postgres, "main"), (ResourceKind::Kv, "kv"), (ResourceKind::Bucket, "bucket")].map(|(kind, name)| instance(kind, name));
    local().self_hosted(engines.iter().copied()).instances(servers)
}

// --- [TESTS] ---------------------------------------------------------------------------

// --- [CONNECTIONS]

#[tokio::test]
async fn each_app_enters_its_own_databases_and_queues_alone_directly_through_the_pooler_and_as_a_reader() -> Outcome {
    const DATABASES: [&str; 4] = ["api_archive", "api_db", "media_store", "postgres"];
    const IDENTITY: &str = "SELECT session_user || '/' || current_user || '@' || current_database()";
    const LOGINS: [(&str, &str, &str, &str); 9] = [
        ("api", "ARCHIVE", "api_archive", "api_archive"),
        ("api", "DB", "api_db", "api_db"),
        ("api", "OUTGOING", "api_db", "api_db"),
        ("api", "TASKS", "api_db", "api_db"),
        ("media", "INBOX", "media_store", "media_store"),
        ("media", "RETURNS", "media_store", "media_store"),
        ("media", "STORE", "media_store", "media_store"),
        ("notify", "OUTGOING", "notify_outgoing", "media_store"),
        ("shop", "REFUNDS", "shop_refunds", "media_store"),
    ];
    const READERS: [(&str, &str, &str, &str); 3] =
        [("api", "ARCHIVE_READ", "api_archive_read", "api_archive"), ("api", "DB_READ", "api_db_read", "api_db"), ("media", "STORE_READ", "media_store_read", "media_store")];
    const REFUSED: &str = "42501";
    const NO_ROUTE: &str = "08P01";
    let (trial, uploads, refunds) = (Checkout::new("access").await?, queue("uploads"), queue("refunds"));
    let [api, media, notify, shop] = ["api", "media", "notify", "shop"].map(|name| app(name, image(BUSYBOX)));
    let apps = [
        api.resources("archive", postgres()).resources("db", postgres()).resources("outgoing", uploads.clone().database("db")).resources("tasks", queue(Unnamed).database("db")),
        media.resources("store", postgres()).resources("inbox", receive(&uploads)).resources("returns", receive(&refunds)),
        notify.resources("outgoing", &uploads),
        shop.resources("refunds", &refunds),
    ];
    trial.declare(&trial.backend().apps(&apps).local(local().instances(instance(ResourceKind::Postgres, "main"))))?;
    trial.converge().await?;
    let connections = Connections::of(&trial, &apps).await?;

    let identity = |role: &str, database: &str| format!("{role}/{role}@{database}");
    let direct = LOGINS.map(|login| (login, REFUSED));
    let reading = READERS.map(|login| (login, NO_ROUTE));
    for (((app, request, role, own), outside), database) in iproduct!(direct.into_iter().chain(reading), DATABASES) {
        let expected = match database {
            _ if own == database => identity(role, own),
            "postgres" => outside.to_owned(),
            _ => REFUSED.to_owned(),
        };
        assert_eq!(answer(&connections.login(app, &format!("{request}_URL"))?.database(database), IDENTITY).await?, expected, "{request} of {app} at {database}");
    }
    for (app, request, role, own) in LOGINS {
        assert_eq!(answer(&connections.login(app, &format!("{request}_POOL_URL"))?, IDENTITY).await?, identity(role, own), "{request} of {app} through the pooler");
    }
    for (address, role, own) in [("app:api/database:db", "api_db", "api_db"), ("app:notify/queue:outgoing", "notify_outgoing", "media_store")] {
        let mut client = trial.engine(&["connect", address]).stdin(Stdio::piped()).spawn()?;
        client.stdin.take().ok_or("`connect` has no input")?.write_all(format!("\\set QUIET on\n\\pset format unaligned\n\\pset tuples_only on\n{IDENTITY};\n").as_bytes()).await?;
        assert_eq!(succeeded(client.wait_with_output().await?)?.trim(), identity(role, own), "`connect {address}`");
    }
    let share_a_session = async |variable: &str| -> Outcome<bool> {
        let login = connections.login("api", variable)?;
        let mut clients = [PgConnection::connect_with(&login).await?, PgConnection::connect_with(&login).await?];
        let mut sessions = Vec::new();
        for client in &mut clients {
            sessions.push(sqlx::query_scalar::<_, i32>("SELECT pg_backend_pid()").fetch_one(client).await?);
        }
        Ok(sessions.iter().all_equal())
    };
    assert_eq!([share_a_session("DB_URL").await?, share_a_session("DB_POOL_URL").await?], [false, true], "whether clients that stay connected share a session, directly and through the pooler");

    let sent = |queue: &str, word: &str| format!("SELECT '{word}' FROM jobs.send('{queue}', '\"{word}\"')");
    let received = |queue: &str| format!("SELECT payload #>> '{{}}' FROM jobs.lease('{queue}', ARRAY(SELECT uuidv7() FROM generate_series(1, 10)), 5, '1 min', NULL) ORDER BY 1");
    let asked = [
        ("api", "DB_URL", "CREATE TABLE note AS SELECT 'kept' AS body".to_owned(), ""),
        ("api", "DB_READ_URL", "SELECT body FROM note".to_owned(), "kept"),
        ("api", "DB_READ_URL", "INSERT INTO note VALUES ('astray')".to_owned(), "25006"),
        ("notify", "OUTGOING_URL", sent("uploads", "direct"), "direct"),
        ("notify", "OUTGOING_POOL_URL", sent("uploads", "pooled"), "pooled"),
        ("notify", "OUTGOING_URL", sent("refunds", "astray"), REFUSED),
        ("shop", "REFUNDS_URL", received("refunds"), REFUSED),
        ("api", "TASKS_POOL_URL", sent("api_tasks", "task"), "task"),
        ("api", "TASKS_URL", received("api_tasks"), "task"),
        ("media", "INBOX_POOL_URL", received("uploads"), "direct pooled"),
    ];
    for (app, variable, statement, expected) in asked {
        assert_eq!(answer(&connections.login(app, variable)?, &statement).await?, expected, "{statement} through {variable} of {app}");
    }
    Ok(())
}

// --- [WITHDRAWAL]

#[rstest]
#[case::valkey_and_seaweedfs(&[])]
#[case::redis_and_rustfs(&[SelfHostedService::Redis, SelfHostedService::Rustfs])]
#[tokio::test]
async fn an_app_loses_its_access_alone_when_it_leaves_finds_its_data_when_it_returns_and_has_no_login_to_what_another_one_adopts(#[case] engines: &[SelfHostedService]) -> Outcome {
    let (trial, both) = (Checkout::new("retired").await?, ["portfolio", "shop"].map(tenant));
    let deploy = async |apps: &[App], overrides: Vec<Override>| {
        trial.declare(&trial.backend().apps(apps).local(sharing(engines).overrides(overrides)))?;
        trial.converge().await
    };
    deploy(&both, Vec::new()).await?;
    let state = trial.state().await?;
    let [portfolio, shop] = [Tenant::recorded(&state, "portfolio")?, Tenant::recorded(&state, "shop")?];
    portfolio.write("portfolio").await?;
    shop.write("shop").await?;
    let pooler = Some(recorded_port(database_server(&state)?, POOLER_PORT)?);
    let mut sessions = Vec::new();
    for (tenant, route) in iproduct!([&portfolio, &shop], [pooler, None]) {
        sessions.push(tenant.session(route).await?);
    }

    let [_, stays] = &both;
    deploy(slice::from_ref(stays), Vec::new()).await?;
    let mut served = Vec::new();
    for session in &mut sessions {
        served.push(sqlx::raw_sql("SELECT 1").execute(session).await.is_ok());
    }
    assert_eq!(served, [false, false, true, true], "a pooled and a direct session of the app that left, then of its neighbor");
    assert_eq!(portfolio.read().await?, array::repeat(Answer::Refused), "row, key and object of the app that left, through its own logins");
    assert_eq!(sqlstate(portfolio.session(pooler).await)?.as_deref(), Some("08P01"), "a new pooled session of the app that left");
    assert_eq!(shop.read().await?, holding(["shop"; 3]), "row, key and object of its neighbor");

    deploy(&both, Vec::new()).await?;
    assert_eq!(portfolio.read().await?, holding(["portfolio"; 3]), "row, key and object of the app that is back, through its former logins");
    assert_eq!(sqlstate(portfolio.session(pooler).await)?, None, "a new pooled session of the app that is back");

    let api = app("api", image(BUSYBOX)).resources("db", postgres()).resources("files", bucket(Unnamed));
    let bound = |app: &App, origin: fn(&'static str) -> Binding| override_(app).resources("db", origin("shop_db")).resources("files", origin("shop-files"));
    let server = database_server(&state)?;
    let (port, PasswordLogin { user: reader, password }) = (recorded_port(server, PORT)?, server.login("shop_db_read").ok_or("the database has no reader")?);
    let reading = async || sqlstate(login(port, reader, password, "shop_db").await);
    assert_eq!(reading().await?, None, "the owner has a login that only reads");
    deploy(slice::from_ref(stays), vec![bound(stays, Binding::existing)]).await?;
    deploy(&[api.clone(), stays.clone()], vec![bound(&api, Binding::adopt), bound(stays, Binding::existing)]).await?;
    let after = trial.state().await?;
    let (adopted, borrowed) = (Tenant::recorded(&after, "shop")?, shop.borrowed(&after)?);
    assert_eq!(borrowed.read().await?, holding(["shop"; 3]), "through the logins the former owner has now");
    let [_, key, _] = holding(["shop"; 3]);
    let former = (shop.read().await?, reading().await?);
    assert_eq!(former, ([Answer::Refused, key, Answer::Refused], Some("28P01".to_owned())), "through those it had as the owner, of which only the one to its own key-value store is left");
    borrowed.write("second").await?;
    let [row, _, object] = adopted.read().await?;
    assert_eq!([row, object], [(); 2].map(|()| Answer::Holds("second".to_owned())), "the new owner reads what its neighbor changed");
    Ok(())
}

#[tokio::test]
async fn a_cache_keeps_its_login_through_another_engine_and_a_new_name_and_leaves_nothing_behind() -> Outcome {
    const LOGIN: &str = "shop_hot";
    let (trial, [shop, store]) = (Checkout::new("cached").await?, ["shop", "store"].map(|name| app(name, image(BUSYBOX))));
    let deploy = async |app: &App, engine: Option<SelfHostedService>| {
        trial.declare(&trial.backend().apps(app).local(local().self_hosted(engine)))?;
        trial.converge().await
    };
    let objects = async || -> Outcome<_> { Ok((trial.docker.components().await?.into_values().collect_vec(), trial.docker.volumes().await?)) };

    deploy(&shop.resources("hot", cache()), None).await?;
    let state = trial.state().await?;
    let issued = state.services.instances.values().exactly_one().map_err(|_| "one server is recorded for one cache")?;
    let answers = async || -> Outcome<String> {
        let state = trial.state().await?;
        let server = state.services.instances.values().exactly_one().map_err(|_| "one server is recorded for one cache")?;
        Ok(call(&stores::login(recorded_port(server, zirbana_valkey::PORT)?, LOGIN, credential(issued, LOGIN)?).await?, &["PING"]).await?)
    };
    let caching = store.clone().aliases("app:shop").resources("hot", cache());
    deploy(&caching, None).await?;
    assert_eq!(answers().await?, "PONG", "to the login that the app had before its new name");
    let (first, volumes) = objects().await?;
    deploy(&caching, Some(SelfHostedService::Redis)).await?;
    let (second, kept) = objects().await?;
    assert_eq!((first == second, kept, answers().await?.as_str()), (false, volumes, "PONG"), "another engine takes over the volume with the logins");
    deploy(&store, None).await?;
    assert_eq!(objects().await?, (Vec::new(), BTreeSet::new()), "neither server nor volume outlasts the request");
    Ok(())
}

// --- [BUCKETS]

#[rstest]
#[case::seaweedfs(None)]
#[case::rustfs(Some(SelfHostedService::Rustfs))]
#[tokio::test]
async fn a_locked_bucket_keeps_its_first_contents_from_each_of_its_apps_until_its_own_lock_goes(#[case] engine: Option<SelfHostedService>) -> Outcome {
    let (trial, kept) = (Checkout::new("locks").await?, || Err::<(), _>("PreconditionFailed".to_owned()));
    let (open, locked) = (|| bucket(Unnamed), || bucket(Unnamed).lock(true));
    let deploy = async |portfolio: zirbana_declarations::Bucket, shop: zirbana_declarations::Bucket| {
        let apps = [("portfolio", portfolio), ("press", open()), ("shop", shop)].map(|(name, files)| app(name, image(BUSYBOX)).resources("files", files));
        let [_, press, _] = &apps;
        let borrowed = override_(press).resources("files", Binding::existing("shop-files"));
        trial.declare(&trial.backend().apps(&apps).local(local().self_hosted(engine).instances(instance(ResourceKind::Bucket, "bucket")).overrides(borrowed)))?;
        trial.converge().await
    };
    deploy(locked(), locked()).await?;
    let state = trial.state().await?;
    let [portfolio, shop] = [Bucket::recorded(&state, "portfolio")?, Bucket::recorded(&state, "shop")?];
    let press = shop.asked_by(&Bucket::recorded(&state, "press")?);
    assert_eq!([portfolio.put("first").await, shop.put("first").await], [Ok(()), Ok(())], "a first write to each locked bucket");
    assert_eq!([portfolio.put("second").await, shop.put("second").await, press.put("second").await], [kept(), kept(), kept()], "a second one, by its owner and by another app");

    deploy(open().expire("12d"), locked()).await?;
    assert_eq!([portfolio.put("second").await, shop.put("second").await], [Ok(()), kept()], "a bucket whose lock is gone, and the one of its neighbor");
    let rules = Bucket::administrator(&trial.docker, &state, "shop", "portfolio").await?.storage().s3().get_bucket_lifecycle_configuration().bucket(portfolio.name()).send().await?;
    assert_eq!(rules.rules().iter().map(|rule| rule.expiration().and_then(LifecycleExpiration::days)).collect::<Vec<_>>(), [Some(12)], "days until its files go");

    deploy(locked(), open()).await?;
    assert_eq!([portfolio.put("third").await, press.put("third").await], [kept(), Ok(())], "a bucket that is locked again, and one that opened to both of its apps");
    assert_eq!(shop.read().await?, Answer::Holds("third".to_owned()), "what the other app wrote");
    Ok(())
}

#[tokio::test]
async fn a_bucket_that_is_missing_or_closed_to_everybody_holds_back_the_apps_that_use_it_alone() -> Outcome {
    const SHARED: &str = "made-elsewhere";
    let trial = Checkout::new("absent").await?;
    let storing = |name: &str| app(name, image(BUSYBOX)).resources("files", bucket(Unnamed));
    let users = ["gallery", "press"].map(storing);
    let deployed = async |beside: &[&str]| -> Outcome<_> {
        let borrowed = users.each_ref().map(|app| override_(app).resources("files", Binding::existing(SHARED)));
        let local = local().instances(instance(ResourceKind::Bucket, "bucket")).overrides(borrowed);
        trial.declare(&trial.backend().apps(&users).apps(beside.iter().map(|name| storing(name))).local(local))?;
        let report = trial.apply().await?;
        let told = users.each_ref().map(|app| report.failures().iter().filter(|failure| failure.contains(&format!("{}/bucket:files", app.address()))).count());
        assert_eq!((told, report.failures().len(), report.withheld().is_empty()), ([1, 1], 2, true), "beside {beside:?}: {report:?}");
        trial.state().await
    };
    let written_twice = async |bucket: Bucket| [bucket.put("first").await, bucket.put("second").await];

    let state = deployed(&["shop"]).await?;
    assert_eq!(written_twice(Bucket::recorded(&state, "shop")?).await, [Ok(()), Ok(())], "writes of an app beside a missing bucket");

    let store = Bucket::administrator(&trial.docker, &state, "shop", "shop").await?.storage();
    store.s3().create_bucket().bucket(SHARED).send().await?;
    let closed = Statement { effect: Effect::Deny, principal: Some("*".into()), action: vec!["s3:ListBucket".to_owned()], resource: vec![format!("arn:aws:s3:::{SHARED}")], ..Statement::default() };
    store.s3().put_bucket_policy().bucket(SHARED).policy(serde_json::to_string(&Policy::from(vec![closed]))?).send().await?;
    let state = deployed(&["blog", "shop"]).await?;
    assert_eq!(written_twice(Bucket::recorded(&state, "blog")?).await, [Ok(()), Ok(())], "writes of a new app beside a bucket that nobody may read, the engine included");
    Ok(())
}
