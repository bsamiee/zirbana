use core::assert_matches;
use core::error::Error;
use core::iter;
use core::num::NonZero;
use core::pin::pin;
use std::collections::{BTreeMap, BTreeSet};
use std::ffi::OsString;
use std::io;

use aws_sdk_s3::error::{DisplayErrorContext, ProvideErrorMetadata};
use aws_sdk_s3::primitives::ByteStream;
use futures::future::join_all;
use futures::join;
use redis::ErrorKind;
use redis::aio::MultiplexedConnection;
use rstest::rstest;
use rustix::process::Signal;
use secrecy::SecretString;
use serde::Deserialize;
use serde_json::{Value, json};
use sqlx::postgres::{PgConnectOptions, PgSslMode};
use sqlx::{Connection, PgConnection};
use sysexits::ExitCode;
use tempfile::TempDir;
use tokio::process::Command;
use tokio::time::timeout;
use url::Url;
use zirbana::decoding::read;
use zirbana::literal;
use zirbana::names::Name;
use zirbana::reference::{Address, RecordedAddress, Segment};
use zirbana_accounts::aws_sdk::AccessKey;
use zirbana_deployment::host::ownership::project;
use zirbana_deployment::rotation::Rotated;
use zirbana_deployment::{Absence, MissingImport};
use zirbana_docker::Project;
use zirbana_faults::{Fault, Pause};
use zirbana_object_storage::{Endpoint, ObjectStorage, REGION};
use zirbana_placement::catalog::ServiceEngine;
use zirbana_postgres::installation::{ADMINISTRATOR, POOLER_PORT, PORT};
use zirbana_postgres_tests::sqlstate;
use zirbana_valkey::key_prefix;

use crate::support::checkout::with;
use crate::support::deployment::{Deployment, WITHIN, app, eventually, internet, unrouted};
use crate::support::machines::{Machine, creates_a_component, newest_copy};
use crate::support::services::recorded_port;
use crate::support::stores::{call, login};
use crate::support::{Report, interrupt_worker, succeeded, unique, variant};

// --- [VALUES] --------------------------------------------------------------------------

pub(super) const DATABASE: &str = "app:studio/database:db";

const ORDERS: Offer = Offer { object: DATABASE, borrowed: "app:shop/database:orders", request: "postgres" };

pub(super) const ROWS: &[Offer] = &[ORDERS];

const KEYS: &[Offer] = &[Offer { object: "app:studio/kv:words", borrowed: "app:shop/kv:orders", request: "kv" }];

const STORES: &[Offer] =
    &[Offer { object: "app:studio/kv:words", borrowed: "app:shop/kv:words", request: "kv" }, Offer { object: "app:studio/bucket:files", borrowed: "app:shop/bucket:files", request: "bucket" }];

// --- [TYPES] ---------------------------------------------------------------------------

pub(super) struct Offer {
    object: &'static str,
    borrowed: &'static str,
    request: &'static str,
}

impl Offer {
    fn key(&self) -> &'static str { self.borrowed.rsplit(':').next().unwrap_or(self.borrowed) }
}

pub(super) struct Consumer<'case, const MACHINES: usize> {
    studio: &'case Deployment<MACHINES>,
    machine: &'case Machine,
    site: Value,
    offers: &'static [Offer],
    name: Name,
    project: Project,
    checkout: TempDir,
    variables: BTreeMap<&'static str, OsString>,
    program: Value,
}

impl<'case, const MACHINES: usize> Consumer<'case, MACHINES> {
    pub(super) fn new(studio: &'case Deployment<MACHINES>, machine: &'case Machine, site: Value, offers: &'static [Offer], purpose: &str) -> Result<Self, Box<dyn Error>> {
        let name = Name::try_new(unique(purpose))?;
        let project = project(&name, &literal!(Name, "production"));
        Ok(Self { studio, machine, site, offers, name, project, checkout: TempDir::new_in(studio.path("."))?, variables: internet().collect(), program: json!({}) })
    }

    pub(super) fn knowing(self, variables: BTreeMap<&'static str, OsString>) -> Self { Self { variables, ..self } }

    pub(super) fn environment(&self) -> String { format!("{}/production", self.name) }

    fn define(&self, granted: Option<(&[RecordedAddress], usize)>) -> io::Result<()> {
        let from = self.offers.first().map(|offer| offer.borrowed);
        let field = |field: &str| json!({ "output": { "from": from, "field": field } });
        let connecting = json!({
            "env": { "DB_HOST": field("host"), "DB_PORT": field("port"), "DB_URL": field("url") },
            "entry": ["sh", "-c", r#"nc -z -w 5 "$DB_HOST" "$DB_PORT" && mkdir -p /www && exec httpd -f -p 8080 -h /www"#]
        });
        let resources = self.offers.iter().map(|offer| (offer.key(), json!({ (offer.request): {} }))).collect::<BTreeMap<_, _>>();
        let shop = with(app("shop", &json!(resources), &json!({ "serve": with(unrouted("shop"), &connecting) })), &self.program);
        let overrides = granted.iter().map(|(granted, _)| {
            let bound = iter::zip(self.offers, *granted).map(|(offer, granted)| (offer.key(), json!({ "granted": granted }))).collect::<BTreeMap<_, _>>();
            json!({ "app": "app:shop", "resources": bound })
        });
        let overrides = overrides.collect::<Vec<_>>();
        let place = granted.iter().map(|(_, copies)| json!({ "workload": "app:shop/process:serve", "replicas": copies })).collect::<Vec<_>>();
        let apps = granted.iter().map(|_| &shop).collect::<Vec<_>>();
        let production = with(json!({ "id": "environment:production", "overrides": overrides, "place": place }), &self.site);
        let document = json!({ "schema": env!("CARGO_PKG_VERSION"), "backend": self.name, "state": self.studio.state_store(), "apps": apps, "environments": [production] });
        fs_err::write(self.checkout.path().join("backend.ts"), format!("export default {document};\n"))
    }

    // --- [COMMANDS]

    pub(super) fn engine(&self, arguments: &[&str]) -> Command {
        let mut command = self.studio.elsewhere(arguments);
        command.current_dir(&self.checkout).envs(&self.variables);
        command
    }

    pub(super) async fn review(&self) -> Result<(), Box<dyn Error>> { self.scale(1).await }

    async fn scale(&self, copies: usize) -> Result<(), Box<dyn Error>> {
        let named = self.offers.iter().map(|offer| format!("{}/production/{}", self.studio.backend, offer.object).parse::<RecordedAddress>()).collect::<Result<Vec<_>, _>>()?;
        self.define(Some((&named, copies)))?;
        let output = timeout(WITHIN, self.engine(&["plan", "--json", "production"]).output()).await??;
        let plan: Value = read(&output.stdout).map_err(|error| format!("{error}: {output:?}"))?;
        let pins = named.iter().map(|named| {
            let missing = plan.get("imports").and_then(|imports| imports.get(named.to_string())?.get("missing")).ok_or_else(|| format!("the plan asks for no revision of {named}: {plan}"))?;
            match serde_path_to_error::deserialize::<_, MissingImport>(missing)?.reason {
                Absence::Unpinned { pin } => Ok(pin),
                other => Err(format!("{named} is not granted: {other:?}").into()),
            }
        });
        Ok(self.define(Some((&pins.collect::<Result<Vec<_>, Box<dyn Error>>>()?, copies)))?)
    }

    pub(super) async fn apply(&self) -> Result<Report, Box<dyn Error>> { Report::read(&timeout(WITHIN, self.engine(&["apply", "--json", "production"]).output()).await??) }

    pub(super) async fn converge(&self) -> Result<(), Box<dyn Error>> { self.apply().await?.whole() }

    async fn let_go(&self) -> Result<(), Box<dyn Error>> {
        self.define(None)?;
        self.converge().await
    }

    async fn install_controller(&self) -> Result<(), Box<dyn Error>> {
        let (credentials, machine) = (self.studio.place_credentials(self.machine).await?, format!("machine:{}", self.machine.name()));
        succeeded(timeout(WITHIN, self.engine(&["controller", "install", "production", &machine, "--credentials", credentials]).output()).await??)?;
        Ok(())
    }

    // --- [OBSERVATIONS]

    async fn program(&self) -> Result<Option<String>, Box<dyn Error>> { newest_copy(&self.machine.docker, &self.project, "app:shop/process:serve").await }

    pub(super) async fn within(&self, command: &[&str]) -> Result<String, Box<dyn Error>> {
        let program = self.program().await?.ok_or_else(|| format!("the app of {} does not run", self.environment()))?;
        Ok(self.machine.exec(&[&["docker", "exec", program.as_str()], command].concat())?)
    }

    pub(super) async fn url(&self) -> Result<Url, Box<dyn Error>> { Ok(self.within(&["printenv", "DB_URL"]).await?.trim().parse()?) }

    async fn pool(&self) -> Result<Url, Box<dyn Error>> { Ok(self.within(&["printenv", "ZIRBANA_ORDERS_POOL_URL"]).await?.trim().parse()?) }

    async fn orders(&self) -> Result<Vec<String>, Box<dyn Error>> { self.ask(&self.url().await?, "SELECT word FROM orders ORDER BY word").await }

    pub(super) async fn ask(&self, url: &Url, statement: &str) -> Result<Vec<String>, Box<dyn Error>> {
        const ASK: &str = r#"mkdir -p "${2%/*}"; cat >"$2"; exec psql "$1" -XAtc "$3""#;
        let authority = parameter(url, "sslrootcert").unwrap_or_else(|| "/tmp/none.crt".to_owned());
        let trusted = if parameter(url, "sslrootcert").is_some() { self.within(&["cat", &authority]).await? } else { String::new() };
        let (network, client) = (format!("--network=container:{}", self.program().await?.ok_or("the app stopped")?), ServiceEngine::Postgres.image().to_string());
        let words = self.machine.system.exec(&["docker", "run", "--rm", "--interactive", &network, &client, "sh", "-ec", ASK, "sh", url.as_str(), &authority, statement], &trusted)?;
        Ok(words.lines().map(str::to_owned).collect())
    }

    async fn word(&self, url: &Url) -> Result<String, Box<dyn Error>> {
        const GET: &str = r#"cat >/tmp/authority.pem; exec timeout 10 valkey-cli -e -u "$1" --cacert /tmp/authority.pem get "$2""#;
        let authority = if url.scheme() == "rediss" { self.within(&["sh", "-c", "cat /etc/ssl/authorities/*.pem"]).await? } else { String::new() };
        let key = [key_prefix("studio_words").as_str(), "word"].concat();
        let (network, client) = (format!("--network=container:{}", self.program().await?.ok_or("the app stopped")?), ServiceEngine::Valkey.image().to_string());
        Ok(self.machine.system.exec(&["docker", "run", "--rm", "--interactive", &network, &client, "sh", "-ec", GET, "sh", url.as_str(), &key], &authority)?)
    }

    async fn stores(&self) -> Result<Stores, Box<dyn Error>> {
        let (state, web) = (self.studio.state().await?, self.studio.machines.first().ok_or("the producer has no machine")?);
        let forwarded = async |share: &str, port: NonZero<u16>| {
            let server = state.services.instances.values().find(|server| server.shares.contains_key(share)).ok_or_else(|| format!("no server is recorded for {share}"))?;
            web.forward(recorded_port(server, port)?).await
        };
        let variable = async |name: &str| Ok::<_, Box<dyn Error>>(self.within(&["printenv", name]).await?.trim().to_owned());
        Ok(Stores {
            keys: forwarded("studio_words", zirbana_valkey::PORT).await?,
            user: variable("ZIRBANA_WORDS_USER").await?,
            password: variable("ZIRBANA_WORDS_PASSWORD").await?.into(),
            files: format!("http://127.0.0.1:{}", forwarded("studio-files", zirbana_object_storage::PORT).await?),
            id: variable("ZIRBANA_FILES_ACCESS_KEY_ID").await?,
            secret: variable("ZIRBANA_FILES_SECRET_ACCESS_KEY").await?,
        })
    }
}

struct Stores {
    keys: NonZero<u16>,
    user: String,
    password: SecretString,
    files: String,
    id: String,
    secret: String,
}

impl Stores {
    async fn session(&self) -> Result<MultiplexedConnection, ErrorKind> { login(self.keys, &self.user, &self.password).await.map_err(|refused| refused.kind()) }

    fn bucket(&self) -> ObjectStorage { ObjectStorage::compatible(&Endpoint::compatible(&self.files, REGION), AccessKey { id: &self.id, secret: &self.secret, session_token: None }) }

    async fn put(&self, bucket: &str) -> Result<(), String> {
        let written = self.bucket().s3().put_object().bucket(bucket).key(&self.id).body(ByteStream::from_static(b"ochre")).send().await;
        written.map(drop).map_err(|refused| refused.code().map_or_else(|| DisplayErrorContext(&refused).to_string(), str::to_owned))
    }

    async fn list(&self, bucket: &str) -> Result<usize, String> {
        let listed = self.bucket().s3().list_objects_v2().bucket(bucket).send().await;
        listed.map(|listed| listed.contents().len()).map_err(|refused| refused.code().map_or_else(|| DisplayErrorContext(&refused).to_string(), str::to_owned))
    }
}

#[derive(Debug, Deserialize)]
struct Revoked {
    outcome: String,
    programs: BTreeMap<Address, Value>,
}

#[derive(Debug, Deserialize)]
struct Listed {
    lent: Vec<Lent>,
}

#[derive(Debug, Deserialize)]
struct Lent {
    consumer: String,
    permit: String,
    logins: Vec<String>,
}

async fn asked(session: &MultiplexedConnection, words: &[&str]) -> Result<Option<String>, Option<String>> { call(session, words).await.map_err(|refused| refused.code().map(str::to_owned)) }

// --- [OPERATIONS] ----------------------------------------------------------------------

pub(super) fn office(studio: &Deployment<2>, machine: &Machine) -> Value {
    let subnet = studio.network.subnet().to_string();
    let network = json!({ "id": "network:office", "blocks": [subnet], "subnets": [{ "cidr": subnet, "machines": [format!("machine:{}", machine.name())] }] });
    json!({ "machines": [machine.declaration()], "networks": [network] })
}

async fn borrowed_during_an_apply(studio: &Deployment<2>, consumer: &Consumer<'_, 2>) -> Result<(), Box<dyn Error>> {
    let ([web, _], pause) = (&studio.machines, Pause::before(0));
    let interception = web.intercept(&pause.point, creates_a_component)?;
    let mut applying = pin!(studio.converge());
    let paused = pause.during(&mut applying).await.map_err(|ended| ended.to_string())?;
    let waiting = consumer.apply().await?;
    assert_eq!(consumer.program().await?, None, "the consumer announces itself after the plan of its producer: {waiting:?}");
    paused.resume();
    applying.await?;
    drop(interception);
    consumer.converge().await
}

pub(super) fn parameter(url: &Url, name: &str) -> Option<String> { url.query_pairs().find(|(parameter, _)| parameter == name).map(|(_, value)| value.into_owned()) }

async fn session(studio: &Deployment<2>, url: &str) -> Result<Result<PgConnection, sqlx::Error>, Box<dyn Error>> { session_at(studio, PORT, url).await }

async fn session_at(studio: &Deployment<2>, port: NonZero<u16>, url: &str) -> Result<Result<PgConnection, sqlx::Error>, Box<dyn Error>> {
    let [web, _] = &studio.machines;
    let port = web.reach(port).await?;
    Ok(PgConnection::connect_with(&url.trim().parse::<PgConnectOptions>()?.host("127.0.0.1").port(port.get()).ssl_mode(PgSslMode::Prefer)).await)
}

fn queries(word: &str) -> Value {
    const MIGRATES: &str = r#"psql "$DB_URL" -v ON_ERROR_STOP=1 -XqAtc "INSERT INTO runs VALUES ('$WORD')""#;
    let env = json!({ "DB_URL": { "output": { "from": ORDERS.borrowed, "field": "url" } }, "WORD": word });
    let processes = json!({
        "migrate": { "entry": ["sh", "-ec", MIGRATES], "env": env, "run": "release" },
        "serve": { "entry": ["sh", "-ec", "exec sleep infinity"], "env": env, "keep": { "stop": { "signal": "KILL" } } }
    });
    json!({ "source": { "image": { "reference": ServiceEngine::Postgres.image().to_string() } }, "processes": processes })
}

// --- [TESTS] ---------------------------------------------------------------------------

#[tokio::test]
async fn each_backend_uses_a_granted_database_by_a_login_of_its_own_until_it_lets_go() -> Result<(), Box<dyn Error>> {
    let studio = Deployment::on("grants", ["web", "edge"]).await?;
    let [web, edge] = &studio.machines;
    let [beside, elsewhere, late] = [("beside", web), ("elsewhere", edge), ("late", edge)].try_map(|(purpose, machine)| Consumer::new(&studio, machine, office(&studio, machine), ROWS, purpose))?;
    let producer = app("studio", &json!({ "db": { "postgres": {} }, "notes": { "postgres": {} } }), &json!({ "serve": unrouted("studio") }));
    let grants = json!([{ "from": DATABASE, "to": [beside.environment()], "access": "write" }, { "from": DATABASE, "to": [elsewhere.environment(), late.environment()] }]);
    let environment = with(office(&studio, web), &json!({ "instances": [{ "id": "instance:rows", "service": "postgres" }] }));
    studio.define(&json!([producer]), &with(environment.clone(), &json!({ "grants": grants })))?;
    studio.converge().await?;
    let before = web.components().await?;

    join_all([beside.review(), elsewhere.review(), late.review()]).await.into_iter().collect::<Result<(), _>>()?;
    let waiting = beside.apply().await?;
    assert_eq!(beside.program().await?, None, "an app runs before anybody opened its import: {waiting:?}");
    studio.converge().await?;
    assert_eq!(web.components().await?, before, "a path on the same machine restarts nothing of the producer");
    let announcing = async {
        elsewhere.apply().await?;
        late.apply().await
    };
    let (converged, announced) = join!(beside.converge(), announcing);
    converged?;
    announced?;
    studio.converge().await?;
    elsewhere.converge().await?;

    let point = Fault::CrashAfter.at(0);
    let interception = edge.intercept(&point, |_, uri| uri.path().ends_with("/containers/create") && uri.query().is_some_and(|query| query.contains(".app.shop.serve")))?;
    let killed = timeout(WITHIN, interrupt_worker(&point, &mut late.engine(&["apply", "production"]), Signal::KILL)).await??;
    drop(interception);
    assert!(killed, "the apply ends before it starts its app");

    let own = web.copy("app:studio/process:serve").await?;
    let owner = web.exec(&["docker", "exec", &own, "printenv", "ZIRBANA_DB_URL"])?;
    sqlx::raw_sql("CREATE TABLE orders AS SELECT 'indigo' AS word").execute(&mut session(&studio, &owner).await??).await?;
    let [writer, reader] = [beside.within(&["printenv", "DB_URL"]).await?, elsewhere.within(&["printenv", "DB_URL"]).await?];
    let insert = async |url: &str| -> Result<Option<String>, Box<dyn Error>> { Ok(sqlstate(sqlx::raw_sql("INSERT INTO orders VALUES ('ochre')").execute(&mut session(&studio, url).await??).await)?) };
    let (written, refused) = (insert(&writer).await?, insert(&reader).await?);
    assert!(written.is_none() && matches!(refused.as_deref(), Some("25006" | "42501")), "to write: {written:?}, to read: {refused:?}");
    for (url, access) in [(&writer, "write"), (&reader, "read")] {
        let mut other = Url::parse(url.trim())?;
        other.set_path("/studio_notes");
        assert_eq!(sqlstate(session(&studio, other.as_str()).await?)?.as_deref(), Some("42501"), "a login to {access} one database enters another one of the producer");
    }
    let orders = async || -> Result<_, Box<dyn Error>> {
        let (written, read) = join!(beside.orders(), elsewhere.orders());
        Ok((written?, read?))
    };
    let expected = ["indigo", "ochre"].map(str::to_owned).to_vec();
    assert_eq!(orders().await?, (expected.clone(), expected.clone()), "a table the producer made after its grants");
    let [near, far] = [beside.pool().await?, elsewhere.pool().await?];
    for (consumer, pool, direct) in [(&beside, &near, &writer), (&elsewhere, &far, &reader)] {
        let direct = Url::parse(direct.trim())?;
        assert_ne!((pool.host_str(), pool.port()), (direct.host_str(), direct.port()), "the pooler answers beside the server");
        assert_eq!((pool.username(), parameter(pool, "sslmode")), (direct.username(), parameter(&direct, "sslmode")), "one login and one kind of transport for both");
        assert_eq!(consumer.ask(pool, "SELECT current_user").await?, [pool.username()], "who signs in at the pooler");
    }
    assert_eq!(parameter(&far, "sslmode").as_deref(), Some("verify-full"), "a pooler on another machine");
    beside.scale(2).await?;
    beside.converge().await?;
    studio.converge().await?;
    assert_eq!(orders().await?, (expected.clone(), expected.clone()), "after a consumer took a second copy, and its producer applied for the larger demand");
    let address = web.exec(&["docker", "inspect", "--format", "{{range .NetworkSettings.Networks}}{{println .IPAddress}}{{end}}", &own])?;
    let address = address.lines().next().ok_or("the producer's app has no address")?;
    web.exec(&["docker", "exec", &own, "nc", "-z", "-w", "2", address, "8080"])?;
    assert!(beside.within(&["nc", "-z", "-w", "2", address, "8080"]).await.is_err(), "a grant of the database opens the app of the producer too");

    studio.define(&json!([]), &environment)?;
    studio.converge().await?;
    let delete = async || timeout(WITHIN, studio.engine(&["destroy", "production", "--delete", DATABASE, "--delete", "app:studio/database:notes", "--apply"]).output()).await;
    let refused = delete().await??;
    assert_eq!(ExitCode::try_from(refused.status), Ok(ExitCode::DataErr), "others use the database: {refused:?}");
    beside.converge().await?;
    assert_eq!(orders().await?, (expected.clone(), expected), "after the producer dropped its app and tried to delete the database");

    beside.let_go().await?;
    studio.converge().await?;
    assert_eq!(sqlstate(session(&studio, &writer).await?)?.as_deref(), Some("28P01"), "the login of a consumer that let go");
    assert_eq!(elsewhere.orders().await?, ["indigo", "ochre"], "the other consumer, after one let go");
    let pooled = async |pool: &Url| -> Result<Option<String>, Box<dyn Error>> { Ok(sqlstate(session_at(&studio, POOLER_PORT, pool.as_str()).await?)?) };
    assert_eq!((pooled(&near).await?.as_deref(), pooled(&far).await?), (Some("08P01"), None), "at the pooler, the login that ended and the one that goes on");
    elsewhere.let_go().await?;
    studio.converge().await?;
    assert_eq!(pooled(&far).await?.as_deref(), Some("08P01"), "at the pooler, after the other one let go too");
    let ended = [sqlstate(session(&studio, &writer).await?)?, sqlstate(session(&studio, &reader).await?)?];
    assert_eq!(ended.each_ref().map(Option::as_deref), [Some("28P01"); 2], "logins of apps that are gone");
    let refused = delete().await??;
    assert_eq!(ExitCode::try_from(refused.status), Ok(ExitCode::DataErr), "a killed apply had announced its use: {refused:?}");
    late.let_go().await?;
    succeeded(delete().await??)?;
    let left = match web.volumes().await?.len() {
        0 => String::new(),
        _ => web.query(ADMINISTRATOR, "SELECT datname FROM pg_database WHERE datname = 'studio_db'").await?,
    };
    assert_eq!(left, "", "the database outlived its deletion");
    Ok(())
}

#[tokio::test]
async fn a_consumer_keeps_its_plain_connections_through_the_first_certificate_until_it_applies_by_itself() -> Result<(), Box<dyn Error>> {
    let studio = Deployment::on("certified", ["web", "edge"]).await?;
    let [web, edge] = &studio.machines;
    let consumer = Consumer::new(&studio, edge, office(&studio, edge), ROWS, "elsewhere")?;
    let environment = with(office(&studio, web), &json!({ "grants": [{ "from": DATABASE, "to": [consumer.environment()] }] }));
    let define = |word: &str| studio.define(&json!([app("studio", &json!({ "db": { "postgres": {} } }), &json!({ "serve": unrouted(word) }))]), &environment);
    define("first")?;
    studio.converge().await?;
    consumer.review().await?;

    define("second")?;
    borrowed_during_an_apply(&studio, &consumer).await?;
    let own = web.copy("app:studio/process:serve").await?;
    let owner = web.exec(&["docker", "exec", &own, "printenv", "ZIRBANA_DB_URL"])?;
    sqlx::raw_sql("CREATE TABLE orders AS SELECT 'indigo' AS word").execute(&mut session(&studio, &owner).await??).await?;
    let (plain, program, words) = (consumer.url().await?, consumer.program().await?, vec!["indigo".to_owned()]);
    assert_eq!((parameter(&plain, "sslmode").as_deref(), consumer.orders().await?), (Some("disable"), words.clone()), "before the server has a certificate");

    for round in ["that brings the certificate", "after it"] {
        studio.converge().await?;
        assert_eq!((consumer.program().await?, consumer.orders().await?), (program.clone(), words.clone()), "new connections of a running consumer, after an apply of its producer {round}");
    }
    consumer.converge().await?;
    let encrypted = consumer.url().await?;
    assert_eq!((parameter(&encrypted, "sslmode").as_deref(), consumer.orders().await?), (Some("verify-full"), words.clone()), "after its own apply");
    studio.converge().await?;
    assert_eq!(consumer.orders().await?, words, "after its producer closed the plain way");
    let unencrypted = Url::parse(&encrypted.as_str().replace("verify-full", "disable"))?;
    for (url, login) in [(&plain, "former"), (&unencrypted, "present")] {
        assert_matches!(consumer.ask(url, "SELECT 1").await, Err(refused) if refused.to_string().contains("no encryption"), "the server still takes the {login} login without encryption");
    }
    Ok(())
}

#[tokio::test]
async fn lent_keys_are_read_without_tls_until_their_consumer_applies_and_the_server_never_restarts_to_end_it() -> Result<(), Box<dyn Error>> {
    const SETS: &str = r#"valkey-cli -e -u "$ZIRBANA_WORDS_URL" set "${ZIRBANA_WORDS_PREFIX}word" indigo && exec sleep infinity"#;
    let studio = Deployment::on("lent", ["web", "edge"]).await?;
    let [web, edge] = &studio.machines;
    let [former, late] = ["former", "late"].try_map(|purpose| Consumer::new(&studio, edge, office(&studio, edge), KEYS, purpose))?;
    let environment = with(office(&studio, web), &json!({ "grants": [{ "from": KEYS[0].object, "to": [former.environment(), late.environment()] }] }));
    let client = json!({ "source": { "image": { "reference": ServiceEngine::Valkey.image().to_string() } } });
    let define = |word: &str| {
        let hold = json!({ "hold": { "entry": ["sh", "-c", SETS], "env": { "WORD": word }, "keep": { "stop": { "signal": "KILL" } } } });
        studio.define(&json!([with(app("studio", &json!({ "words": { "kv": {} } }), &hold), &client)]), &environment)
    };
    let server = async || -> Result<Vec<String>, Box<dyn Error>> {
        let running = web.components().await?.into_iter().filter(|(address, _)| matches!(address.root(), Segment::Instance(_)));
        Ok(running.map(|(_, container)| container).collect())
    };
    define("first")?;
    studio.converge().await?;
    former.review().await?;
    define("second")?;
    borrowed_during_an_apply(&studio, &former).await?;
    let (plain, word) = (former.url().await?, "indigo".to_owned());
    assert_eq!((plain.scheme(), former.word(&plain).await?), ("redis", word.clone()), "before the server has a certificate");
    let socket = format!("{}:{}", plain.host_str().ok_or("the address has no host")?, plain.port().ok_or("the address has no port")?);

    studio.converge().await?;
    let certified = server().await?;
    assert_eq!(former.word(&plain).await?, word, "a running consumer, after the apply that brings the certificate");
    late.review().await?;
    late.apply().await?;
    studio.converge().await?;
    late.converge().await?;
    let encrypted = late.url().await?;
    assert_eq!((encrypted.scheme(), late.word(&encrypted).await?), ("rediss", word.clone()), "a consumer that came after the certificate");
    assert_eq!(former.word(&plain).await?, word, "a running consumer, beside one with TLS");

    former.converge().await?;
    let moved = former.url().await?;
    assert_eq!((moved.scheme(), former.word(&moved).await?), ("rediss", word), "after its own apply");
    let is_open = || edge.exec(&["timeout", "5", "bash", "-c", r#"exec 3<>"/dev/tcp/${0%:*}/${0##*:}""#, &socket]).is_ok();
    assert!(is_open(), "the port without TLS closes with an apply of the producer, not of the consumer");
    studio.converge().await?;
    assert!(!is_open(), "the port without TLS still answers another machine after everybody left it");
    assert_eq!(server().await?, certified, "the server that got the certificate went on through all of this");
    Ok(())
}

#[rstest]
#[case::on_valkey_and_seaweedfs(&[])]
#[case::on_redis_and_rustfs(&["redis", "rustfs"])]
#[tokio::test]
async fn a_consumer_reaches_the_keys_and_the_bucket_it_was_lent_alone_until_it_lets_go(#[case] selected: &[&str]) -> Result<(), Box<dyn Error>> {
    let studio = Deployment::on("stores", ["web", "edge"]).await?;
    let [web, edge] = &studio.machines;
    let [reading, writing] = ["reading", "writing"].try_map(|purpose| Consumer::new(&studio, edge, office(&studio, edge), STORES, purpose))?;
    let resources = json!({ "words": { "kv": {} }, "notes": { "kv": {} }, "files": { "bucket": {} }, "drafts": { "bucket": {} } });
    let grants = STORES.iter().flat_map(|offer| [(&reading, "read"), (&writing, "write")].map(|(consumer, access)| json!({ "from": offer.object, "to": [consumer.environment()], "access": access })));
    let instances = json!([{ "id": "instance:keys", "service": "kv" }, { "id": "instance:objects", "service": "bucket" }]);
    let environment = with(office(&studio, web), &json!({ "grants": grants.collect::<Vec<_>>(), "selfHosted": selected, "instances": instances }));
    studio.define(&json!([app("studio", &resources, &json!({ "serve": unrouted("studio") }))]), &environment)?;
    studio.converge().await?;
    join_all([reading.review(), writing.review()]).await.into_iter().collect::<Result<(), _>>()?;
    reading.apply().await?;
    writing.apply().await?;
    studio.converge().await?;
    join_all([reading.converge(), writing.converge()]).await.into_iter().collect::<Result<(), _>>()?;
    let before = web.components().await?;
    let [reader, writer] = [reading.stores().await?, writing.stores().await?];
    let (reads, writes) = (reader.session().await.map_err(|refused| format!("{refused:?}"))?, writer.session().await.map_err(|refused| format!("{refused:?}"))?);
    let [word, note] = ["studio_words", "studio_notes"].map(|namespace| [key_prefix(namespace).as_str(), "word"].concat());

    assert_eq!(asked(&writes, &["SET", &word, "indigo"]).await, Ok(Some("OK".to_owned())), "a login to write");
    assert_eq!(asked(&reads, &["GET", &word]).await, Ok(Some("indigo".to_owned())), "a login to read");
    for (session, words, access) in
        [(&reads, vec!["SET", &word, "ochre"], "read"), (&reads, vec!["GET", &note], "read"), (&writes, vec!["GET", &note], "write"), (&writes, vec!["ACL", "LIST"], "write")]
    {
        assert_eq!(asked(session, &words).await, Err(Some("NOPERM".to_owned())), "{words:?} by a login to {access}");
    }
    let denied = Err("AccessDenied".to_owned());
    assert_eq!((writer.put("studio-files").await, reader.list("studio-files").await), (Ok(()), Ok(1)), "one writes to the bucket, and the other one reads it");
    assert_eq!(reader.put("studio-files").await, denied, "a key to read");
    assert_eq!(
        [reader.list("studio-drafts").await.map(drop), writer.list("studio-drafts").await.map(drop), writer.put("studio-drafts").await],
        [denied.clone(), denied.clone(), denied],
        "the bucket beside it"
    );

    writing.let_go().await?;
    studio.converge().await?;
    assert_eq!(asked(&writes, &["GET", &word]).await, Err(None), "the server closes a session that was open when its login ended");
    assert_eq!(writer.session().await.err(), Some(ErrorKind::AuthenticationFailed), "a login that ended");
    assert_eq!(writer.list("studio-files").await, Err("InvalidAccessKeyId".to_owned()), "a key that ended");
    assert_eq!((asked(&reads, &["GET", &word]).await, reader.list("studio-files").await), (Ok(Some("indigo".to_owned())), Ok(1)), "the other consumer, in the session it had open");
    assert_eq!(web.components().await?, before, "containers of the producer");
    Ok(())
}

#[tokio::test]
async fn controllers_bring_a_login_to_a_waiting_app_replace_it_and_end_it_while_another_consumer_goes_on() -> Result<(), Box<dyn Error>> {
    let studio = Deployment::on("story", ["web", "edge"]).await?.with_shared_state().await?;
    let [web, edge] = &studio.machines;
    let steady = Consumer::new(&studio, web, office(&studio, web), ROWS, "steady")?;
    let mut story = Consumer::new(&studio, edge, office(&studio, edge), ROWS, "story")?;
    let grants = json!([{ "from": DATABASE, "to": [steady.environment(), story.environment()], "access": "write" }]);
    let environment = with(office(&studio, web), &json!({ "grants": grants }));
    studio.define(&json!([app("studio", &json!({ "db": { "postgres": {} } }), &json!({ "serve": unrouted("studio") }))]), &environment)?;
    studio.converge().await?;
    let own = web.copy("app:studio/process:serve").await?;
    let owner = web.exec(&["docker", "exec", &own, "printenv", "ZIRBANA_DB_URL"])?;
    sqlx::raw_sql("CREATE TABLE orders AS SELECT 'indigo' AS word; CREATE TABLE runs (word text)").execute(&mut session(&studio, &owner).await??).await?;
    steady.review().await?;
    steady.apply().await?;
    studio.converge().await?;
    steady.converge().await?;
    let (program, words) = (steady.program().await?, vec!["indigo".to_owned()]);
    let goes_on = async |step: &str| -> Result<(), Box<dyn Error>> {
        assert_eq!((steady.program().await?, steady.orders().await?), (program.clone(), words.clone()), "the other consumer, after {step}");
        Ok(())
    };
    let refused = async |url: &Url| {
        eventually(async || {
            let state = sqlstate(session(&studio, url.as_str()).await?)?;
            (state.as_deref() == Some("28P01")).ok_or_else(|| format!("the login of {url} answers {state:?}\n{}", studio.controller_journals()).into())
        })
        .await
    };

    studio.install_controller(web).await?;
    story.define(None)?;
    story.install_controller().await?;
    story.program = queries("applied");
    story.review().await?;
    let waiting = story.apply().await?;
    let held = waiting.withheld.keys().filter_map(|address| address.split('/').next()).collect::<BTreeSet<_>>();
    assert_eq!(held, BTreeSet::from(["app:shop"]), "what the first `apply` leaves out until somebody issues the login: {waiting:?}");
    story.program = queries("edited");
    story.review().await?;
    let first = eventually(async || story.url().await).await.map_err(|error| format!("the app never started: {error}\n{}", studio.controller_journals()))?;
    let ran = web.query("studio_db", "SELECT word FROM runs").await?;
    assert_eq!((story.within(&["printenv", "WORD"]).await?.trim(), ran.trim()), ("applied", "applied"), "the version that waited, and each run of its release task");
    goes_on("a login for somebody else").await?;

    let rotated = timeout(WITHIN, studio.engine(&["rotate", "production", DATABASE, "--apply", "--json"]).envs(internet()).output()).await??;
    let rotated: Rotated = variant(succeeded(rotated)?.as_bytes())?;
    let next = eventually(async || {
        let url = story.url().await?;
        (url.username() != first.username()).then_some(url).ok_or_else(|| "the app holds its former login".into())
    });
    let next = next.await.map_err(|error| format!("{error}, after {rotated:?}\n{}", studio.controller_journals()))?;
    refused(&first).await?;
    assert_eq!(story.orders().await?, words, "with the next login");
    goes_on("a rotation, which its own `apply` follows later").await?;

    let open = session(&studio, next.as_str()).await??;
    let consumer = story.environment();
    let revoked: Revoked = studio.answer(&["grant", "revoke", "production", DATABASE, &consumer, "--apply"]).await?;
    assert_eq!((revoked.outcome.as_str(), revoked.programs.into_keys().collect::<Vec<_>>()), ("ended", vec!["app:shop".parse::<Address>()?]), "who lost its access");
    let sessions = format!("SELECT count(*) FROM pg_stat_activity WHERE usename = '{}'", next.username());
    assert_eq!(web.query(ADMINISTRATOR, &sessions).await?.trim(), "0", "sessions that were open at the revocation");
    drop(open);
    refused(&next).await?;
    studio.converge().await?;
    let Listed { lent } = studio.answer(&["grant", "list", "production"]).await?;
    let [ended] = lent.iter().filter(|lent| lent.consumer == consumer).collect::<Vec<_>>()[..] else { return Err(format!("one lease of {consumer}: {lent:?}").into()) };
    assert_eq!((ended.permit.as_str(), ended.logins.as_slice()), ("revoked", [].as_slice()), "after an `apply` of a definition that still offers it");
    goes_on("a revocation").await?;

    let held = steady.url().await?;
    steady.let_go().await?;
    refused(&held).await?;
    studio.define(&json!([]), &office(&studio, web))?;
    studio.converge().await?;
    succeeded(timeout(WITHIN, studio.engine(&["destroy", "production", "--delete", DATABASE, "--apply"]).envs(internet()).output()).await??)?;
    Ok(())
}
