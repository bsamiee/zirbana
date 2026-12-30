use core::error::Error;
use core::net::IpAddr;
use std::collections::{BTreeMap, BTreeSet};
use std::error::Report;
use std::io::Cursor;

use futures::future::join_all;
use jiff::Timestamp;
use rstest::rstest;
use secrecy::SecretString;
use sqlx::{AssertSqlSafe, Connection, PgConnection};
use url::Host;
use zirbana_docker::Namespace;
use zirbana_postgres::PostgresError;
use zirbana_postgres::backup::{ExcludedExtension, Snapshot};
use zirbana_postgres::docker::{Cleared, Instance, Preparation, ServerCopy, rehearse, sanitize};
use zirbana_postgres::installation::{Installation, PORT};
use zirbana_postgres_tests::{OwnServer, PASSWORD, SharedServer, image, unique};

// --- [VALUES] --------------------------------------------------------------------------

const NAMESPACE: Namespace = Namespace::new("zirbana-tests");

const PLACES: [&str; 8] = ["ali.archived", "ali.mapping", "ali.omitted", "ali.queued", "ali.role", "ali.row", "ali.setting", "ali.statistics"];

const CONTENTS: &str = "
    CREATE EXTENSION postgres_fdw;
    CREATE EXTENSION pgmq;
    CREATE SERVER ledger FOREIGN DATA WRAPPER postgres_fdw OPTIONS (host 'ledger.example.com');
    CREATE USER MAPPING FOR PUBLIC SERVER ledger OPTIONS (user 'shop', password 'ali.mapping');
    SELECT pgmq.create('changes');
    SELECT pgmq.archive('changes', pgmq.send('changes', '{\"to\": \"ali.archived\"}'));
    SELECT pgmq.send('changes', '{\"to\": \"ali.queued\"}');
    CREATE SCHEMA audit;
    CREATE TABLE audit.change (id bigint GENERATED ALWAYS AS IDENTITY, note text) PARTITION BY LIST (note);
    CREATE TABLE audit.change_rest PARTITION OF audit.change DEFAULT;
    INSERT INTO audit.change (note) SELECT 'ali.omitted' FROM generate_series(1, 40);
    CREATE TABLE person (id int PRIMARY KEY, email text NOT NULL, nickname text);
    CREATE INDEX person_nickname ON person (upper(nickname));
    CREATE STATISTICS person_names (mcv) ON email, nickname FROM person;
    INSERT INTO person SELECT id, 'ali.row@example.com', 'ali.statistics' FROM generate_series(1, 40) id;
    ALTER TABLE person ENABLE ROW LEVEL SECURITY, FORCE ROW LEVEL SECURITY;
    CREATE MATERIALIZED VIEW nickname AS SELECT nickname, count(*) FROM person GROUP BY nickname;
    CREATE FUNCTION announce() RETURNS trigger LANGUAGE plpgsql AS $$BEGIN
        INSERT INTO audit.change (note) VALUES (OLD.email);
        PERFORM pgmq.send('changes', to_jsonb(OLD));
        RETURN NEW;
    END$$;
    CREATE TRIGGER announced AFTER UPDATE ON person FOR EACH ROW EXECUTE FUNCTION announce();
    SELECT lo_from_bytea(0, 'photo');
    ANALYZE;";

const PEOPLE: &str = "CREATE TABLE people.person AS SELECT id, 'ali.row' AS name FROM generate_series(1, 40) id;
    ALTER TABLE people.person ENABLE ROW LEVEL SECURITY; SELECT lo_from_bytea(0, 'photo');";

const SCHEDULER: &str = "CREATE SCHEMA schedule;
    CREATE TYPE schedule.state AS ENUM ('on', 'off');
    CREATE DOMAIN schedule.command AS text CHECK (VALUE <> '');
    CREATE TABLE schedule.job (id bigint PRIMARY KEY, command text);
    ALTER TABLE schedule.job ENABLE ROW LEVEL SECURITY;
    SELECT pg_catalog.pg_extension_config_dump('schedule.job', '');";

// --- [FIXTURES] ------------------------------------------------------------------------

fn preparation(files: &[(&str, &str)], omit: &[&str]) -> Preparation {
    let sanitize = files.iter().map(|&(name, sql)| (name.into(), sql.as_bytes().to_vec())).collect();
    Preparation { sanitize, omit: omit.iter().map(|&pattern| pattern.to_owned()).collect(), ..Preparation::default() }
}

async fn places(server: &SharedServer, archive: &[u8]) -> Result<BTreeSet<&'static str>, Box<dyn Error>> {
    const PRINT: &str = r#"cat "$0"/*/manifest.json && pg_restore --file=- "$0"/* && rm -r "$0""#;
    let (password, folder) = (SecretString::from(PASSWORD), format!("/tmp/{}", unique("archive")));
    let container = server.server("tests", &password).container();
    server.output("postgres", &["mkdir", &folder]).await?;
    container.docker.upload_archive(&container.project.container_name(container.name), &folder, Cursor::new(archive.to_vec())).await?;
    let text = server.output("postgres", &["sh", "-c", PRINT, &folder]).await?;
    Ok(PLACES.into_iter().filter(|place| text.contains(place)).collect())
}

async fn counted(server: &SharedServer, database: &str, counts: &str) -> Result<Vec<i64>, sqlx::Error> {
    let mut session = PgConnection::connect_with(&server.login(database)).await?;
    let counts = sqlx::query_scalar(AssertSqlSafe(format!("SELECT ARRAY[{counts}]"))).fetch_one(&mut session).await?;
    session.close().await.map(|()| counts)
}

struct Shop {
    server: SharedServer,
    name: String,
    role: String,
    snapshot: Snapshot,
    archive: Vec<u8>,
}

impl Shop {
    async fn new() -> Result<Self, Box<dyn Error>> {
        let (server, password, role) = (SharedServer::of_this_run()?, SecretString::from(PASSWORD), unique("person").replace('-', "_"));
        let name = server.create_database("shop").await?;
        server.administer(format!("CREATE ROLE {role}; ALTER ROLE {role} SET shop.contact = 'ali.role'; ALTER DATABASE {name} SET shop.salt = 'ali.setting'")).await?;
        let mut session = PgConnection::connect_with(&server.login(&name)).await?;
        sqlx::raw_sql(CONTENTS).execute(&mut session).await?;
        sqlx::raw_sql(AssertSqlSafe(format!("GRANT SELECT ON person TO {role}"))).execute(&mut session).await?;
        session.close().await?;
        let mut archive = Vec::new();
        let snapshot = Box::pin(server.server("tests", &password).dump(&name, &mut archive)).await?;
        Ok(Self { server, name, role, snapshot, archive })
    }

    async fn sanitized(&self, preparation: &Preparation) -> Result<(Snapshot, BTreeSet<String>, Vec<u8>), PostgresError> {
        let password = SecretString::from(PASSWORD);
        let container = self.server.server("tests", &password).container();
        let (original, mut archive) = (Cursor::new(self.archive.clone()), Vec::new());
        let (snapshot, prepared) = Box::pin(sanitize(container.docker, &NAMESPACE, &self.snapshot.image, original, preparation, &mut archive)).await?;
        Ok((snapshot, prepared.cleared.iter().map(ToString::to_string).collect(), archive))
    }

    async fn removed(&self) -> Result<(), sqlx::Error> {
        let Self { server, name, role, .. } = self;
        server.administer(format!("DROP DATABASE {name} WITH (FORCE)")).await?;
        server.administer(format!("DROP ROLE {role}")).await
    }
}

struct Hosted {
    server: SharedServer,
    password: SecretString,
    host: Host,
    name: String,
    administrator: String,
    owner: String,
}

impl Hosted {
    async fn new(membership: &str, before: &str, contents: &str) -> Result<Self, Box<dyn Error>> {
        const INSTALL: &str = r#"mkdir -p "$0/extension" && cd "$0/extension" && printf %s "$1" >scheduler--1.6.sql && printf "default_version = '1.6'\nschema = pg_catalog\n" >scheduler.control"#;
        let (server, password) = (SharedServer::of_this_run()?, SecretString::from(PASSWORD));
        let [administrator, owner] = ["administrator", "owner"].map(|role| unique(role).replace('-', "_"));
        let (name, folder) = (server.create_database("hosted").await?, format!("/tmp/{}", unique("extensions")));
        let roles = format!(
            "CREATE ROLE {administrator} LOGIN CREATEDB CREATEROLE PASSWORD '{PASSWORD}'; CREATE ROLE {owner}; GRANT {owner} TO {administrator} WITH {membership};
             ALTER DATABASE {name} OWNER TO {administrator}; ALTER DATABASE {name} SET shop.salt = 'ali.setting'"
        );
        server.administer(roles).await?;
        server.output("postgres", &["sh", "-ec", INSTALL, &folder, SCHEDULER]).await?;
        let mut session = PgConnection::connect_with(&server.login(&name)).await?;
        let contents = format!("SET extension_control_path = '{folder}:$system'; CREATE SCHEMA people AUTHORIZATION {owner}; {before}; SET ROLE {owner}; {contents}; RESET ROLE; ANALYZE");
        sqlx::raw_sql(AssertSqlSafe(contents)).execute(&mut session).await?;
        session.close().await?;
        server.output("postgres", &["rm", "-r", &folder]).await?;
        let direct = server.server("tests", &password);
        let container = direct.container();
        let inspected = container.docker.container(&container.project.container_name(container.name)).await?;
        let networks = inspected.and_then(|held| held.inspection.network_settings?.networks).unwrap_or_default();
        let address = networks.into_values().find_map(|network| network.ip_address?.parse::<IpAddr>().ok()).ok_or("the server has no address on the bridge")?;
        let host = match address {
            IpAddr::V4(address) => Host::Ipv4(address),
            IpAddr::V6(address) => Host::Ipv6(address),
        };
        Ok(Self { server, password, host, name, administrator, owner })
    }

    const fn direct(&self) -> Instance<'_> { self.server.server("tests", &self.password) }

    fn login(&self) -> zirbana_postgres::Connection<'_> { zirbana_postgres::Connection { host: &self.host, port: PORT, user: &self.administrator, password: &self.password, database: &self.name, .. } }

    async fn removed(&self) -> Result<(), sqlx::Error> {
        let Self { server, name, administrator, owner, .. } = self;
        server.administer(format!("DROP DATABASE {name} WITH (FORCE)")).await?;
        server.administer(format!("DROP ROLE {administrator}; DROP ROLE {owner}")).await
    }
}

// --- [TESTS] ---------------------------------------------------------------------------

#[tokio::test]
async fn nothing_the_sql_replaced_is_left_anywhere_in_a_sanitized_archive() -> Result<(), Box<dyn Error>> {
    let shop = Shop::new().await?;
    let files = [
        ("20_people.sql", "UPDATE person SET email = format('person%s@example.com', id), nickname = left(chosen.name, 3) FROM chosen;"),
        ("10_names.sql", "CREATE TEMPORARY TABLE chosen AS SELECT 'somebody' AS name;"),
    ];
    let (snapshot, cleared, archive) = shop.sanitized(&preparation(&files, &["audit.*", "audti.*"])).await?;
    let (original, left) = (places(&shop.server, &shop.archive).await?, places(&shop.server, &archive).await?);
    assert_eq!((original, left), (PLACES.into(), BTreeSet::new()), "places that name Ali before and after");

    let expected = [
        Cleared::Rows("audit.change".to_owned()),
        Cleared::Rows("audit.change_rest".to_owned()),
        Cleared::Unmatched("audti.*".to_owned()),
        Cleared::Queue("changes".to_owned()),
        Cleared::ForeignServer("ledger".to_owned()),
        Cleared::LargeObjects(1),
    ];
    assert_eq!(cleared, expected.iter().map(ToString::to_string).collect(), "what the report names");
    assert_eq!((snapshot.captured, snapshot.settings), (shop.snapshot.captured, BTreeMap::new()), "cutoff and server settings of the archive");

    let (password, target) = (SecretString::from(PASSWORD), format!("{}_copy", shop.name));
    let restored = Box::pin(shop.server.server("tests", &password).recover(Cursor::new(archive), &target)).await?;
    let counts = "(SELECT count(*) FROM person WHERE nickname = 'som'), (SELECT count FROM nickname WHERE nickname = 'som'), (SELECT count(*) FROM pg_stats WHERE tablename = 'person'), \
        (SELECT count(*) FROM pg_sequences WHERE last_value IS NOT NULL)";
    let (found, want) = ((restored.changed, counted(&shop.server, &target, counts).await?), (Vec::new(), vec![40, 40, 3, 0]));
    assert_eq!(found, want, "differences, then people, their view, the statistics of their columns and the sequences that still count");
    shop.server.administer(format!("DROP DATABASE {target} WITH (FORCE)")).await?;
    Ok(shop.removed().await?)
}

#[tokio::test]
async fn sql_that_fails_is_reported_by_place_and_reason_and_quotes_no_row() -> Result<(), Box<dyn Error>> {
    const FAILURES: [(&str, &[&str]); 5] = [
        ("SELECT 1;\nALTER TABLE person ADD CONSTRAINT one_email UNIQUE (email);", &["sanitize.sql:2", "23505", "one_email"]),
        ("DO $$BEGIN RAISE EXCEPTION '%', (SELECT min(email) FROM person); END$$;", &["sanitize.sql:1", "P0001"]),
        ("DO $$BEGIN EXECUTE (SELECT 'DROP TABLE ' || quote_literal(min(email)) FROM person); END$$;", &["42601"]),
        ("UPDATE person SET phone = NULL;", &["sanitize.sql:1", "42703", "phone"]),
        ("\\! env", &["sanitize.sql:1", "restricted"]),
    ];
    let shop = Shop::new().await?;
    let reports = join_all(FAILURES.map(async |(sql, told)| {
        let failure = shop.sanitized(&preparation(&[("sanitize.sql", sql)], &[])).await.err();
        (sql, told, failure.map(|failure| Report::new(failure).to_string()))
    }));
    let misreported = reports.await.into_iter().filter(|(_, told, report)| report.as_ref().is_none_or(|report| report.contains("ali.") || !told.iter().all(|word| report.contains(word))));
    assert_eq!(misreported.collect::<Vec<_>>(), [], "SQL, the words its report needs, and a report that quotes a row, lacks a word or is missing");
    Ok(shop.removed().await?)
}

#[tokio::test]
async fn labels_of_the_anonymizer_are_a_way_to_sanitize() -> Result<(), Box<dyn Error>> {
    let settings = Installation::requested([("shop", ["anon"])])?.parameters(&BTreeMap::<String, String>::new())?;
    let own = OwnServer::start(image("postgres")?, &settings).await?;
    let ([direct, _], server, [mut original, mut archive]) = (own.ports, own.server(), [Vec::new(), Vec::new()]);
    sqlx::raw_sql("CREATE DATABASE shop").execute(&mut own.login(direct, "postgres", "postgres").await?).await?;
    let labelled = "CREATE EXTENSION anon; CREATE TABLE person AS SELECT id, 'ali.row' AS name FROM generate_series(1, 40) id;
        SECURITY LABEL FOR anon ON COLUMN person.name IS 'MASKED WITH VALUE ''somebody'''";
    sqlx::raw_sql(labelled).execute(&mut own.login(direct, "postgres", "shop").await?).await?;
    let mut administrator = own.login(direct, "postgres", "postgres").await?;
    sqlx::raw_sql("ALTER SYSTEM SET synchronous_standby_names = 'absent'").execute(&mut administrator).await?;
    sqlx::raw_sql("SELECT pg_reload_conf()").execute(&mut administrator).await?;
    let snapshot = Box::pin(server.dump("shop", &mut original)).await?;
    sqlx::raw_sql("ALTER SYSTEM RESET synchronous_standby_names").execute(&mut administrator).await?;
    sqlx::raw_sql("SELECT pg_reload_conf()").execute(&mut administrator).await?;
    let masking = preparation(&[("mask.sql", "SELECT anon.anonymize_database();")], &[]);
    Box::pin(sanitize(&own.docker, &NAMESPACE, &snapshot.image, Cursor::new(original), &masking, &mut archive)).await?;
    Box::pin(server.recover(Cursor::new(archive), "copy")).await?;
    let names = sqlx::query_as::<_, (String, i64)>("SELECT name, count(*) FROM person GROUP BY name").fetch_all(&mut own.login(direct, "postgres", "copy").await?).await?;
    assert_eq!(names, [("somebody".to_owned(), 40)], "names in the sanitized copy");
    Ok(())
}

#[rstest]
#[case::who_has_the_rights_of_every_owner("INHERIT TRUE")]
#[case::who_may_grant_them_alone("ADMIN TRUE, INHERIT FALSE, SET FALSE")]
#[tokio::test]
async fn an_administrator_who_is_no_superuser_can_have_a_hosted_database_sanitized(#[case] membership: &str) -> Result<(), Box<dyn Error>> {
    let hosted = Hosted::new(membership, "", PEOPLE).await?;
    let (server, name, container, login) = (&hosted.server, &hosted.name, hosted.direct().container(), hosted.login());
    let (files, mut archive) = ([("people.sql", "SELECT lo_unlink(oid) FROM pg_largeobject_metadata; UPDATE people.person SET name = 'somebody';")], Vec::new());
    let (preparation, image) = (preparation(&files, &[]), image("postgres")?);
    let copy = ServerCopy { connection: login, captured: Timestamp::UNIX_EPOCH };
    let (snapshot, prepared) = Box::pin(copy.sanitize(container.docker, &NAMESPACE, &image, &preparation, &mut archive)).await?;
    assert_eq!((places(server, &archive).await?, prepared.cleared), (BTreeSet::new(), Vec::new()), "places that name Ali, and the report");
    let original = counted(server, name, "(SELECT count(*) FROM people.person WHERE name = 'ali.row')").await?;
    assert_eq!((original, snapshot.captured), (vec![0], Timestamp::UNIX_EPOCH), "original rows on the copy, and the time of its data");

    let target = format!("{name}_copy");
    Box::pin(hosted.direct().recover(Cursor::new(archive), &target)).await?;
    assert_eq!(counted(server, &target, "(SELECT count(*) FROM people.person WHERE name = 'somebody')").await?, [40], "people in the sanitized copy");
    server.administer(format!("DROP DATABASE {target} WITH (FORCE)")).await?;
    Ok(hosted.removed().await?)
}

#[rstest]
#[case::that_nothing_needs_stays_behind_with_its_rows("", &[])]
#[case::that_a_column_and_a_table_need_is_refused(
    "CREATE TABLE people.visit (planned schedule.state); CREATE TABLE schedule.extra (id int);",
    &["table column people.visit.planned", "table schedule.extra"]
)]
#[tokio::test]
async fn an_extension_the_image_lacks(#[case] objects: &str, #[case] needing: &[&str]) -> Result<(), Box<dyn Error>> {
    let extension = format!("CREATE EXTENSION scheduler; INSERT INTO schedule.job VALUES (1, 'ali.row'); {objects}");
    let hosted = Hosted::new("INHERIT TRUE", &extension, PEOPLE).await?;
    let (server, name, direct, login) = (&hosted.server, &hosted.name, hosted.direct(), hosted.login());
    let (docker, image, unchanged, target) = (direct.container().docker, image("postgres")?, preparation(&[], &[]), format!("{name}_copy"));
    let [mut whole, mut dumped, mut copied] = [const { Vec::new() }; 3];
    let captured = Box::pin(direct.dump(name, &mut whole)).await?;
    assert_eq!(captured.excluded, BTreeSet::new(), "what an archive of the server that has the extension leaves out");
    let copy = ServerCopy { connection: login, captured: Timestamp::UNIX_EPOCH };
    let outcomes = [
        ("restore", Box::pin(direct.recover(Cursor::new(whole.clone()), &target)).await.map(|restored| restored.excluded)),
        ("rehearsal", Box::pin(rehearse(docker, &NAMESPACE, &captured.image, Cursor::new(whole))).await.map(|restored| restored.excluded)),
        ("hosted capture", Box::pin(login.dump(docker, &NAMESPACE, &image, &mut dumped)).await.map(|snapshot| snapshot.excluded)),
        ("sanitized server", Box::pin(copy.sanitize(docker, &NAMESPACE, &image, &unchanged, &mut copied)).await.map(|(snapshot, _)| snapshot.excluded)),
    ];
    let answers = outcomes.map(|(way, outcome)| match outcome {
        Ok(excluded) => Ok((way, (excluded, Vec::new()))),
        Err(PostgresError::Extensions(needed)) => Ok((way, (BTreeSet::new(), needed.into_iter().flat_map(|needed| needed.objects).collect()))),
        Err(other) => Err(other),
    });
    let answers = answers.into_iter().collect::<Result<BTreeMap<_, _>, _>>()?;
    let scheduler = ExcludedExtension { name: "scheduler".to_owned(), version: "1.6".to_owned(), tables: ["schedule.job".to_owned()].into() };
    let left_out = needing.is_empty().then_some(scheduler).into_iter().collect::<BTreeSet<_>>();
    let expected = (left_out, needing.iter().map(|&object| object.to_owned()).collect::<Vec<_>>());
    let ways = ["restore", "rehearsal", "hosted capture", "sanitized server"];
    assert_eq!(answers, ways.map(|way| (way, expected.clone())).into(), "what each way leaves out, or the objects it is refused for");

    let written = [&dumped, &copied].map(|archive| !archive.is_empty());
    assert_eq!(written, [needing.is_empty(); 2], "whether an archive was begun");
    if needing.is_empty() {
        server.administer(format!("DROP DATABASE {target} WITH (FORCE)")).await?;
        Box::pin(direct.recover(Cursor::new(dumped), &target)).await?;
        let counts = "(SELECT count(*) FROM people.person WHERE name = 'ali.row'), (SELECT count(*) FROM pg_namespace WHERE nspname = 'schedule')";
        assert_eq!(counted(server, &target, counts).await?, [40, 0], "people and schemas of the extension in a copy from the hosted capture");
        server.administer(format!("DROP DATABASE {target} WITH (FORCE)")).await?;
    }
    Ok(hosted.removed().await?)
}
