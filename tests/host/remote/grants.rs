use core::array;
use core::assert_matches;
use core::num::NonZero;

use sqlx::PgConnection;
use sysexits::ExitCode;
use url::Url;
use zirbana_accounts_tests::Outcome;
use zirbana_declarations::{Access, App, Process, ProcessRun, ResourceKind, Unnamed, bucket, environment, grant, granted, instance, kv, override_, place, postgres};
use zirbana_faults::Pause;
use zirbana_placement::catalog::ServiceEngine;
use zirbana_postgres::installation::{ADMINISTRATOR, POOLER_PORT, PORT};
use zirbana_postgres_tests::sqlstate;

use crate::support::deployment::{APPLY, Deployment, Neighbor, servers};
use crate::support::machines::{DIRECT, Machine, POOLED, creates_a_component};
use crate::support::programs::{client, idle, unrouted};
use crate::support::stores::{Answer, Tenant, holding};
use crate::support::{Invocation, WITHIN};

// --- [VALUES] --------------------------------------------------------------------------

const SHOP: &str = "app:shop/process:serve";

// --- [OPERATIONS] ----------------------------------------------------------------------

async fn given(side: &Neighbor<'_>, program: &str, variable: &str) -> Outcome<Url> { Ok(side.docker.inside(program, &format!(r#"printf %s "${variable}""#)).await?.parse()?) }

async fn let_go(side: &Neighbor<'_>) -> Outcome { side.deploy(&side.backend().environments(side.production())).await }

async fn session(web: &Machine, port: NonZero<u16>, login: &Url) -> Outcome<Result<PgConnection, sqlx::Error>> {
    let password = login.password().unwrap_or_default().into();
    Ok(zirbana_postgres_tests::login(web.reach(port).await?, login.username(), &password, login.path().trim_start_matches('/')).await)
}

fn transport(url: &Url) -> String { url.query_pairs().find(|(parameter, _)| parameter == "sslmode").map_or_else(|| url.scheme().to_owned(), |(_, mode)| mode.into_owned()) }

// --- [TESTS] ---------------------------------------------------------------------------

#[tokio::test]
async fn each_backend_uses_what_it_was_granted_by_logins_of_its_own_until_they_are_revoked_or_it_lets_go() -> Outcome {
    let studio = &Deployment::on("grants", ["web", "edge"]).await?;
    let ([web, edge], db, cart, files) = (&studio.machines, postgres(), kv(), bucket(Unnamed));
    let [beside, elsewhere] = [("beside", web), ("elsewhere", edge)].try_map(|(purpose, machine)| studio.beside(machine, purpose))?;
    let using = |app: App| app.resources("db", &db).resources("cart", &cart).resources("files", &files);
    let [owner, neighbor] = ["studio", "desk"].map(|name| using(unrouted(name, name)));
    let caller = &using(client("shop", ServiceEngine::Postgres)).processes("serve", idle());
    let lending = |to: &Neighbor<'_>, access: Access| {
        let lent = [grant(owner.select(&db), to.environment()), grant(owner.select(&cart), to.environment()), grant(owner.select(&files), to.environment())];
        lent.map(|object| object.access(access))
    };
    let lent = [owner.select(&db).address()?, owner.select(&cart).address()?, owner.select(&files).address()?];
    let contracts = || lent.each_ref().map(|object| studio.lends(object));
    let borrowing = |side: &Neighbor<'_>, copies: i32| {
        let (backend, production) = (side.backend(), side.production().networks(studio.office_of([side.machine])));
        move |[rows, keys, objects]: &[String; 3]| {
            let bound = override_(caller).resources("db", granted::database(rows)).resources("cart", granted::kv(keys)).resources("files", granted::bucket(objects));
            backend.clone().apps(caller).environments(production.clone().overrides(bound).place(place(caller).replicas(copies)))
        }
    };
    let production = environment("production").machines(web).networks(studio.office_of([web])).instances(servers());
    let granting = production.clone().grants(lending(&beside, Access::Write)).grants(lending(&elsewhere, Access::Read));
    studio.deploy(&studio.backend().apps([&owner, &neighbor]).environments(granting)).await?;
    let before = web.components().await?;
    beside.obtains(studio, contracts(), borrowing(&beside, 1)).await?;
    assert_eq!(web.components().await?, before, "a path on the same machine restarts nothing of the producer");
    elsewhere.obtains(studio, contracts(), borrowing(&elsewhere, 1)).await?;
    beside.obtains(studio, contracts(), borrowing(&beside, 2)).await?;

    // --- [ACCESS]

    let state = studio.state().await?;
    let [own, foreign] = [Tenant::recorded(&state, "studio")?.through(web).await?, Tenant::recorded(&state, "desk")?.through(web).await?];
    let [writer, reader] = [own.lent_to(&beside.docker, SHOP).await?, own.lent_to(&elsewhere.docker, SHOP).await?];
    foreign.write("foreign").await?;
    own.write("first").await?;
    writer.write("second").await?;
    assert_eq!(reader.attempt("third").await?, array::repeat(Answer::Denied), "a login to read changes nothing");
    let hold = async || Outcome::Ok([writer.read().await?, reader.read().await?]);
    let second = [holding(["second"; 3]), holding(["second"; 3])];
    assert_eq!(hold().await?, second, "a table, a key and an object that the producer made after its grants and one of the two copies of a consumer changed");
    for (login, access) in [(&writer, "write"), (&reader, "read")] {
        assert_eq!(foreign.asked_by(login).read().await?, array::repeat(Answer::Denied), "a login to {access} enters what its producer lends nobody");
    }
    for side in [&beside, &elsewhere] {
        let [direct, pooled] = [given(side, SHOP, "ZIRBANA_DB_URL").await?, given(side, SHOP, "ZIRBANA_DB_POOL_URL").await?];
        assert_ne!((pooled.host_str(), pooled.port()), (direct.host_str(), direct.port()), "the pooler answers beside the server");
        assert_eq!(transport(&pooled), transport(&direct), "one kind of transport for both");
        assert_eq!([side.docker.psql(SHOP, DIRECT, "SELECT current_user").await?, side.docker.psql(SHOP, POOLED, "SELECT current_user").await?], [pooled.username(); 2], "one login for both");
    }
    assert_eq!(transport(&given(&elsewhere, SHOP, "ZIRBANA_DB_POOL_URL").await?), "verify-full", "a pooler on another machine");
    let addresses = web.inside(owner.address(), "for address in $(hostname -i); do nc -z -w 2 $address 8080 || exit; done; hostname -i").await?;
    let entering = beside.docker.inside(SHOP, &format!("for address in {addresses}; do timeout 2 bash -c \"</dev/tcp/$address/8080\" && exit; done; exit 1")).await;
    assert_matches!(entering, Err(_), "a grant of the data opens the app of the producer too");

    // --- [WITHDRAWALS]

    let [_, keys, _] = &lent;
    studio.engine(&["grant", "revoke", "production", keys, &elsewhere.environment(), "--apply"]).text().await?;
    let [row, _, object] = holding(["second"; 3]);
    let revoked = [holding(["second"; 3]), [row, Answer::Refused, object]];
    assert_eq!(hold().await?, revoked, "a consumer whose access to the keys was revoked");
    studio.deploy(&studio.backend().environments(production)).await?;
    let delete = || {
        let mut command = studio.engine(&["destroy", "production", "--apply"]);
        command.args(lent.iter().chain(&lent.each_ref().map(|object| object.replace("studio", "desk"))).map(|object| format!("--delete={object}")));
        command
    };
    delete().refused(ExitCode::DataErr).await.map_err(|failure| format!("others use the data: {failure}"))?;
    beside.converge().await?;
    assert_eq!(hold().await?, revoked, "after the producer dropped its apps and tried to delete their data");

    let pooler = Some(web.reach(POOLER_PORT).await?);
    let at_pooler = async || Outcome::Ok([sqlstate(writer.session(pooler).await)?, sqlstate(reader.session(pooler).await)?]);
    let running = async || Outcome::Ok([web.copy("instance:rows").await?, web.copy("instance:keys").await?, web.copy("instance:files").await?]);
    let standing = running().await?;
    let_go(&beside).await?;
    studio.converge().await?;
    let [_, others] = revoked;
    assert_eq!(hold().await?, [array::repeat(Answer::Refused), others], "a consumer that let go, and one that goes on");
    assert_eq!(at_pooler().await?, [Some("08P01".to_owned()), None], "the same at the pooler");
    assert_eq!(running().await?, standing, "servers of the producer");
    let_go(&elsewhere).await?;
    studio.converge().await?;
    assert_eq!((hold().await?, at_pooler().await?), (array::repeat(array::repeat(Answer::Refused)), array::repeat(Some("08P01".to_owned()))), "logins of apps that are gone");
    delete().text().await?;
    let left = match web.volumes().await?.len() {
        0 => "0".to_owned(),
        _ => web.query(ADMINISTRATOR, "SELECT count(*) FROM pg_database WHERE datname IN ('studio_db', 'desk_db')").await?,
    };
    assert_eq!(left, "0", "databases that outlived their deletion");
    Ok(())
}

#[tokio::test]
async fn a_consumer_keeps_its_plain_connections_through_the_first_certificate_until_it_applies_by_itself() -> Outcome {
    const SET: &str = r#"valkey-cli -e -u "$ZIRBANA_CART_URL" set "${ZIRBANA_CART_PREFIX}word" indigo"#;
    const GET: &str = r#"valkey-cli -e -u "$ZIRBANA_CART_URL" ${ZIRBANA_CART_AUTHORITY:+--cacert "$ZIRBANA_CART_AUTHORITY"} get "${ZIRBANA_CART_PREFIX}word""#;
    const PLAIN: [&str; 4] = ["disable", "redis", "indigo", "indigo"];
    const ENCRYPTED: [&str; 4] = ["verify-full", "rediss", "indigo", "indigo"];
    let studio = &Deployment::on("certified", ["web", "edge"]).await?;
    let ([web, edge], db, cart) = (&studio.machines, postgres(), kv());
    let [former, late] = ["former", "late"].try_map(|purpose| studio.beside(edge, purpose))?;
    let apps = |word: &str| {
        let store = client("store", ServiceEngine::Postgres).resources("db", &db);
        [store, client("till", ServiceEngine::Valkey).resources("cart", &cart)].map(|app| app.env("WORD", word).processes("serve", idle()))
    };
    let [store, till] = &apps("first");
    let (rows, keys) = (store.select(&db), till.select(&cart));
    let producing = |word: &str| {
        let to = [former.environment(), late.environment()];
        let production = environment("production").machines(web).networks(studio.office_of([web])).instances(instance(ResourceKind::Kv, "keys"));
        studio.backend().apps(apps(word)).environments(production.grants([grant(&rows, to.clone()), grant(&keys, to)]))
    };
    let contracts = [studio.lends(rows.address()?), studio.lends(keys.address()?)];
    let borrowing = |side: &Neighbor<'_>| {
        let (backend, production) = (side.backend(), side.production().networks(studio.office_of([side.machine])));
        move |[rows, keys]: &[String; 2]| {
            let bound = [override_(store).resources("db", granted::database(rows)), override_(till).resources("cart", granted::kv(keys))];
            backend.clone().apps([store, till]).environments(production.clone().overrides(bound))
        }
    };
    let connects = async |side: &Neighbor<'_>| -> Outcome<[String; 4]> {
        let urls = [given(side, "app:store", "ZIRBANA_DB_URL").await?, given(side, "app:till", "ZIRBANA_CART_URL").await?];
        let [rows, keys] = urls.each_ref().map(transport);
        Ok([rows, keys, side.docker.psql("app:store", DIRECT, "SELECT word FROM kept").await?, side.docker.inside("app:till", GET).await?])
    };
    studio.deploy(&producing("first")).await?;
    web.psql("app:store", DIRECT, "CREATE TABLE kept AS SELECT 'indigo' AS word").await?;
    web.inside("app:till", SET).await?;

    former.borrows(contracts.clone(), borrowing(&former)).await?;
    studio.declare(&producing("second"))?;
    let applying = web.hold(&mut studio.engine(APPLY), Pause::before(0), creates_a_component).await?;
    let waiting = former.apply().await?;
    assert_eq!([former.docker.newest("app:store").await?, former.docker.newest("app:till").await?], [None, None], "the consumer announces itself after the plan of its producer: {waiting:?}");
    applying.report().await?.whole()?;
    former.converge().await?;
    let [plain_rows, plain_keys] = [given(&former, "app:store", "ZIRBANA_DB_URL").await?, given(&former, "app:till", "ZIRBANA_CART_URL").await?];
    let running = former.docker.components().await?;
    let goes_on = async |moment: &str| -> Outcome {
        assert_eq!(connects(&former).await?, PLAIN, "new connections of a running consumer, {moment}");
        assert_eq!(former.docker.components().await?, running, "its programs, {moment}");
        Ok(())
    };
    goes_on("before the servers have a certificate").await?;
    studio.converge().await?;
    let certified = web.copy("instance:keys").await?;
    goes_on("after the apply that brings the certificate").await?;
    late.obtains(studio, contracts, borrowing(&late)).await?;
    assert_eq!(connects(&late).await?, ENCRYPTED, "a consumer that came after the certificate");
    goes_on("beside one with TLS").await?;

    former.converge().await?;
    assert_eq!(connects(&former).await?, ENCRYPTED, "after its own apply");
    let socket = format!("{}:{}", plain_keys.host_str().ok_or("the address has no host")?, plain_keys.port().ok_or("the address has no port")?);
    assert!(edge.reaches(&socket), "the port without TLS closes with an apply of the producer, not of the consumer");
    studio.converge().await?;
    assert!(!edge.reaches(&socket), "the port without TLS still answers another machine after everybody left it");
    assert_eq!(connects(&former).await?, ENCRYPTED, "after its producer closed the plain way");
    assert_eq!(web.copy("instance:keys").await?, certified, "the server that got the certificate went on through all of this");
    let unencrypted = given(&former, "app:store", "ZIRBANA_DB_URL").await?.as_str().replace("verify-full", "disable");
    for (url, login) in [(plain_rows.as_str(), "former"), (&unencrypted, "present")] {
        let refused = former.docker.psql("app:store", url, "SELECT 1").await;
        assert_matches!(refused, Err(refused) if refused.to_string().contains("no encryption"), "the server still takes the {login} login without encryption");
    }
    Ok(())
}

#[tokio::test]
async fn controllers_bring_a_login_to_a_waiting_app_replace_it_and_end_it_while_another_consumer_goes_on() -> Outcome {
    const RUNS: &str = r#"psql "$ZIRBANA_DB_URL" -v ON_ERROR_STOP=1 -Xqc "INSERT INTO runs VALUES ('$WORD')""#;
    const ORDERS: &str = "SELECT string_agg(word, ',') FROM orders";
    let studio = &Deployment::on("story", ["web", "edge"]).await?.with_shared_state().await?;
    let ([web, edge], db) = (&studio.machines, postgres());
    let [steady, story] = [("steady", web), ("story", edge)].try_map(|(purpose, machine)| studio.beside(machine, purpose))?;
    let owner = client("studio", ServiceEngine::Postgres).resources("db", &db).processes("serve", idle());
    let (lent, object) = (owner.select(&db), owner.select(&db).address()?);
    let production = |on: &Machine| environment("production").machines(on).networks(studio.office_of([on]));
    let lending = grant(&lent, [steady.environment(), story.environment()]).access(Access::Write);
    let borrowing = |side: &Neighbor<'_>, word: &str| {
        let migrating = Process::new().entry(["sh", "-ec", RUNS]).run(ProcessRun::release());
        let caller = client("shop", ServiceEngine::Postgres).resources("db", &db).env("WORD", word).processes("migrate", migrating).processes("serve", idle());
        let (backend, production) = (side.backend(), production(side.machine));
        move |[contract]: &[String; 1]| {
            let bound = override_(&caller).resources("db", granted::database(contract));
            backend.clone().apps(&caller).environments(production.clone().overrides(bound))
        }
    };
    studio.deploy(&studio.backend().apps(&owner).environments(production(web).grants(lending))).await?;
    web.psql(owner.address(), DIRECT, "CREATE TABLE orders AS SELECT 'indigo' AS word; CREATE TABLE runs (word text)").await?;
    steady.obtains(studio, [studio.lends(&object)], borrowing(&steady, "steady")).await?;
    let program = steady.docker.copy(SHOP).await?;
    let goes_on = async |step: &str| -> Outcome {
        assert_eq!([steady.docker.copy(SHOP).await?, steady.docker.psql(SHOP, DIRECT, ORDERS).await?], [program.as_str(), "indigo"], "the other consumer, after {step}");
        Ok(())
    };
    let ends = async |login: &Url| {
        let signing_in = async || Ok(sqlstate(session(web, PORT, login).await?)?);
        studio.until(WITHIN, signing_in, |state| state.as_deref() == Some("28P01")).await.map(drop)
    };

    studio.install_controller(web).await?;
    story.declare(&story.backend().environments(production(edge)))?;
    let credentials = studio.place_credentials(edge).await?;
    story.engine(&["controller", "install", "production", &edge.handle().address(), "--credentials", credentials]).text().await?;
    story.borrows([studio.lends(&object)], borrowing(&story, "applied")).await?;
    let withheld = story.apply().await?.withheld();
    assert!(!withheld.is_empty() && withheld.iter().all(|address| address.starts_with("app:shop")), "what the first `apply` leaves out until somebody issues the login: {withheld:?}");
    story.borrows([studio.lends(&object)], borrowing(&story, "edited")).await?;
    let first = studio.until(WITHIN, async || given(&story, SHOP, "ZIRBANA_DB_URL").await, |_| true).await?;
    let ran = web.query("studio_db", "SELECT string_agg(word, ',' ORDER BY word) FROM runs").await?;
    assert_eq!([&*story.docker.inside(SHOP, "printenv WORD").await?, &ran], ["applied", "applied,steady"], "the version that waited, and one run of each release task");
    goes_on("a login for somebody else").await?;

    studio.engine(&["rotate", "production", &object, "--apply"]).text().await?;
    let next = studio.until(WITHIN, async || given(&story, SHOP, "ZIRBANA_DB_URL").await, |url| url.username() != first.username()).await?;
    ends(&first).await?;
    assert_eq!(story.docker.psql(SHOP, DIRECT, ORDERS).await?, "indigo", "with the next login");
    goes_on("a rotation, which its own `apply` follows later").await?;

    let open = session(web, PORT, &next).await??;
    studio.engine(&["grant", "revoke", "production", &object, &story.environment(), "--apply"]).text().await?;
    let sessions = format!("SELECT count(*) FROM pg_stat_activity WHERE usename = '{}'", next.username());
    assert_eq!(web.query(ADMINISTRATOR, &sessions).await?, "0", "sessions that were open at the revocation");
    drop(open);
    ends(&next).await?;
    studio.converge().await?;
    assert_eq!(sqlstate(session(web, PORT, &next).await?)?.as_deref(), Some("28P01"), "after an `apply` of a definition that still offers it");
    goes_on("a revocation").await?;

    let held = given(&steady, SHOP, "ZIRBANA_DB_URL").await?;
    let_go(&steady).await?;
    ends(&held).await?;
    studio.deploy(&studio.backend().environments(production(web))).await?;
    studio.engine(&["destroy", "production", "--delete", &object, "--apply"]).text().await.map(drop)
}
