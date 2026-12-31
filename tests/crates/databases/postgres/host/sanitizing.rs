use core::error::Error;
use core::net::IpAddr;
use std::collections::{BTreeMap, BTreeSet};
use std::error::Report;
use std::io::Cursor;

use futures::future::join_all;
use jiff::Timestamp;
use rstest::rstest;
use sqlx::AssertSqlSafe;
use url::Host;
use zirbana_postgres::backup::{ExcludedExtension, Snapshot};
use zirbana_postgres::docker::{Cleared, Instance, Preparation, ServerCopy, rehearse, sanitize};
use zirbana_postgres::installation::{ADMINISTRATOR, Installation, PORT};
use zirbana_postgres::{Connection, PostgresError};
use zirbana_postgres_tests::{Database, OwnServer, PASSWORD, SharedServer, image, unique};

// --- [VALUES] --------------------------------------------------------------------------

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
    let (container, folder) = (server.server("tests").container(), format!("/tmp/{}", unique("archive")));
    server.output(ADMINISTRATOR, &["mkdir", &folder]).await?;
    container.docker.upload_archive(&container.docker.project.container_name(container.name), &folder, Cursor::new(archive.to_vec())).await?;
    let text = server.output(ADMINISTRATOR, &["sh", "-c", PRINT, &folder]).await?;
    Ok(PLACES.into_iter().filter(|place| text.contains(place)).collect())
}

async fn counted(server: &SharedServer, database: &str, counts: &str) -> Result<Vec<i64>, sqlx::Error> {
    sqlx::query_scalar(AssertSqlSafe(format!("SELECT ARRAY[{counts}]"))).fetch_one(&server.connect(database)).await
}

struct Shop {
    database: Database,
    snapshot: Snapshot,
    archive: Vec<u8>,
}

impl Shop {
    async fn new() -> Result<Self, Box<dyn Error>> {
        let database = SharedServer::of_this_run()?.database("shop").await?;
        let (name, server) = (&database.name, &database.server);
        let role = format!("CREATE ROLE {name}_reader; ALTER ROLE {name}_reader SET shop.contact = 'ali.role'; ALTER DATABASE {name} SET shop.salt = 'ali.setting'");
        database.execute(format!("{role}; {CONTENTS} GRANT SELECT ON person TO {name}_reader")).await?;
        let mut archive = Vec::new();
        let snapshot = Box::pin(server.server("tests").dump(name, &mut archive)).await?;
        Ok(Self { database, snapshot, archive })
    }

    async fn sanitized(&self, preparation: &Preparation) -> Result<(Snapshot, BTreeSet<String>, Vec<u8>), PostgresError> {
        let server = &self.database.server;
        let (docker, original, mut archive) = (server.server("tests").container().docker, Cursor::new(self.archive.clone()), Vec::new());
        let (snapshot, prepared) = Box::pin(sanitize(docker, &self.snapshot.image, original, preparation, &mut archive)).await?;
        Ok((snapshot, prepared.cleared.iter().map(ToString::to_string).collect(), archive))
    }
}

struct Copies {
    excluded: [Result<BTreeSet<ExcludedExtension>, PostgresError>; 4],
    archives: [Vec<u8>; 2],
}

struct Hosted {
    database: Database,
    host: Host,
    administrator: String,
}

impl Hosted {
    async fn new(membership: &str, before: &str) -> Result<Self, Box<dyn Error>> {
        const INSTALL: &str = r#"mkdir -p "$0/extension" && cd "$0/extension" && printf %s "$1" >scheduler--1.6.sql && printf "default_version = '1.6'\nschema = pg_catalog\n" >scheduler.control"#;
        let database = SharedServer::of_this_run()?.database("hosted").await?;
        let (name, server, folder) = (&database.name, &database.server, format!("/tmp/{}", unique("extensions")));
        let [administrator, owner] = ["administrator", "owner"].map(|role| format!("{name}_{role}"));
        server.output(ADMINISTRATOR, &["sh", "-ec", INSTALL, &folder, SCHEDULER]).await?;
        let contents = format!(
            "CREATE ROLE {administrator} LOGIN CREATEDB CREATEROLE PASSWORD '{PASSWORD}'; CREATE ROLE {owner}; GRANT {owner} TO {administrator} WITH {membership};
             ALTER DATABASE {name} OWNER TO {administrator}; ALTER DATABASE {name} SET shop.salt = 'ali.setting'; SET extension_control_path = '{folder}:$system';
             CREATE SCHEMA people AUTHORIZATION {owner}; {before}; SET ROLE {owner}; {PEOPLE} RESET ROLE; ANALYZE"
        );
        database.execute(contents).await?;
        server.output(ADMINISTRATOR, &["rm", "-r", &folder]).await?;
        let container = server.server("tests").container();
        let inspected = container.docker.container(&container.docker.project.container_name(container.name)).await?;
        let networks = inspected.and_then(|held| held.inspection.network_settings?.networks).unwrap_or_default();
        let address = networks.into_values().find_map(|network| network.ip_address?.parse::<IpAddr>().ok()).ok_or("the server has no address on the bridge")?;
        let host = match address {
            IpAddr::V4(address) => Host::Ipv4(address),
            IpAddr::V6(address) => Host::Ipv6(address),
        };
        Ok(Self { database, host, administrator })
    }

    const fn direct(&self) -> Instance<'_> { self.database.server.server("tests") }

    fn copy(&self) -> ServerCopy<'_> {
        let connection = Connection { host: &self.host, port: PORT, user: &self.administrator, password: self.database.server.password, database: &self.database.name, .. };
        ServerCopy { connection, captured: Timestamp::UNIX_EPOCH }
    }

    async fn copies(&self, target: &str) -> Result<Copies, Box<dyn Error>> {
        let (direct, copy, image, unchanged) = (self.direct(), self.copy(), image("postgres")?, preparation(&[], &[]));
        let (docker, [mut whole, mut dumped, mut sanitized]) = (direct.container().docker, [const { Vec::new() }; 3]);
        let captured = Box::pin(direct.dump(&self.database.name, &mut whole)).await?;
        assert_eq!(captured.excluded, BTreeSet::new(), "what an archive of the server that has the extension leaves out");
        let excluded = [
            Box::pin(direct.recover(Cursor::new(whole.clone()), target)).await.map(|restored| restored.excluded),
            Box::pin(rehearse(docker, &captured.image, Cursor::new(whole))).await.map(|restored| restored.excluded),
            Box::pin(copy.connection.dump(docker, &image, &mut dumped)).await.map(|snapshot| snapshot.excluded),
            Box::pin(copy.sanitize(docker, &image, &unchanged, &mut sanitized)).await.map(|(snapshot, _)| snapshot.excluded),
        ];
        Ok(Copies { excluded, archives: [dumped, sanitized] })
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
    let server = &shop.database.server;
    assert_eq!([places(server, &shop.archive).await?, places(server, &archive).await?], [PLACES.into(), BTreeSet::new()], "places that name Ali before and after");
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

    let target = format!("{}_copy", shop.database.name);
    let restored = Box::pin(server.server("tests").recover(Cursor::new(archive), &target)).await?;
    let counts = "(SELECT count(*) FROM person WHERE nickname = 'som'), (SELECT count FROM nickname WHERE nickname = 'som'), (SELECT count(*) FROM pg_stats WHERE tablename = 'person'), \
        (SELECT count(*) FROM pg_sequences WHERE last_value IS NOT NULL)";
    let found = (restored.changed, counted(server, &target, counts).await?);
    assert_eq!(found, (Vec::new(), vec![40, 40, 3, 0]), "differences, then people, their view, the statistics of their columns and the sequences that still count");
    Ok(())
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
    Ok(())
}

#[tokio::test]
async fn labels_of_the_anonymizer_are_a_way_to_sanitize() -> Result<(), Box<dyn Error>> {
    let settings = Installation::requested([("shop", ["anon"])])?.parameters(&BTreeMap::<String, String>::new())?;
    let own = OwnServer::start(image("postgres")?, &settings).await?;
    let (server, [mut original, mut archive]) = (own.server(), [Vec::new(), Vec::new()]);
    own.execute(ADMINISTRATOR, &["CREATE DATABASE shop"]).await?;
    let labelled = "CREATE EXTENSION anon; CREATE TABLE person AS SELECT id, 'ali.row' AS name FROM generate_series(1, 40) id;
        SECURITY LABEL FOR anon ON COLUMN person.name IS 'MASKED WITH VALUE ''somebody'''";
    own.execute("shop", &[labelled, "ALTER SYSTEM SET synchronous_standby_names = 'absent'", "SELECT pg_reload_conf()"]).await?;
    let snapshot = Box::pin(server.dump("shop", &mut original)).await?;
    own.execute(ADMINISTRATOR, &["ALTER SYSTEM RESET synchronous_standby_names", "SELECT pg_reload_conf()"]).await?;
    let masking = preparation(&[("mask.sql", "SELECT anon.anonymize_database();")], &[]);
    Box::pin(sanitize(&own.docker, &snapshot.image, Cursor::new(original), &masking, &mut archive)).await?;
    Box::pin(server.recover(Cursor::new(archive), "copy")).await?;
    let names = "SELECT string_agg(DISTINCT name, ' ') || ' ' || count(*) FROM person";
    assert_eq!(own.value::<String>("copy", names).await?, "somebody 40", "names in the sanitized copy, and its rows");
    Ok(())
}

#[rstest]
#[case::who_has_the_rights_of_every_owner("INHERIT TRUE")]
#[case::who_may_grant_them_alone("ADMIN TRUE, INHERIT FALSE, SET FALSE")]
#[tokio::test]
async fn an_administrator_who_is_no_superuser_can_have_a_hosted_database_sanitized(#[case] membership: &str) -> Result<(), Box<dyn Error>> {
    let hosted = Hosted::new(membership, "").await?;
    let (direct, Database { name, server, .. }, mut archive) = (hosted.direct(), &hosted.database, Vec::new());
    let changes = preparation(&[("people.sql", "SELECT lo_unlink(oid) FROM pg_largeobject_metadata; UPDATE people.person SET name = 'somebody';")], &[]);
    let (snapshot, prepared) = Box::pin(hosted.copy().sanitize(direct.container().docker, &image("postgres")?, &changes, &mut archive)).await?;
    assert_eq!((places(server, &archive).await?, prepared.cleared), (BTreeSet::new(), Vec::new()), "places that name Ali, and the report");
    let original = counted(server, name, "(SELECT count(*) FROM people.person WHERE name = 'ali.row')").await?;
    assert_eq!((original, snapshot.captured), (vec![0], Timestamp::UNIX_EPOCH), "original rows on the copy, and the time of its data");
    let target = format!("{name}_copy");
    Box::pin(direct.recover(Cursor::new(archive), &target)).await?;
    assert_eq!(counted(server, &target, "(SELECT count(*) FROM people.person WHERE name = 'somebody')").await?, [40], "people in the sanitized copy");
    Ok(())
}

#[tokio::test]
async fn an_extension_the_image_lacks_and_nothing_needs_stays_behind_with_its_rows() -> Result<(), Box<dyn Error>> {
    let hosted = Hosted::new("INHERIT TRUE", "CREATE EXTENSION scheduler; INSERT INTO schedule.job VALUES (1, 'ali.row')").await?;
    let [first, second] = ["first", "second"].map(|copy| format!("{}_{copy}", hosted.database.name));
    let Copies { excluded, archives: [dumped, _] } = hosted.copies(&first).await?;
    let scheduler = ExcludedExtension { name: "scheduler".to_owned(), version: "1.6".to_owned(), tables: ["schedule.job".to_owned()].into() };
    let left_out = excluded.into_iter().collect::<Result<Vec<_>, _>>()?;
    assert_eq!(left_out, vec![BTreeSet::from([scheduler]); 4], "what a restore, a rehearsal, a hosted capture and a sanitized server leave out");
    Box::pin(hosted.direct().recover(Cursor::new(dumped), &second)).await?;
    let counts = "(SELECT count(*) FROM people.person WHERE name = 'ali.row'), (SELECT count(*) FROM pg_namespace WHERE nspname = 'schedule')";
    assert_eq!(counted(&hosted.database.server, &second, counts).await?, [40, 0], "people and schemas of the extension in a copy from the hosted capture");
    Ok(())
}

#[tokio::test]
async fn an_extension_the_image_lacks_is_refused_by_the_objects_that_need_it() -> Result<(), Box<dyn Error>> {
    let needing = "CREATE EXTENSION scheduler; CREATE TABLE people.visit (planned schedule.state); CREATE TABLE schedule.extra (id int)";
    let hosted = Hosted::new("INHERIT TRUE", needing).await?;
    let Copies { excluded, archives } = hosted.copies(&format!("{}_copy", hosted.database.name)).await?;
    let objects = excluded.into_iter().map(|answer| match answer {
        Err(PostgresError::Extensions(needed)) => Ok(needed.into_iter().flat_map(|needed| needed.objects).collect::<Vec<_>>()),
        other => Err(format!("{other:?} for an extension that objects need")),
    });
    let refused = ["table column people.visit.planned", "table schedule.extra"].map(str::to_owned).to_vec();
    assert_eq!(objects.collect::<Result<Vec<_>, _>>()?, vec![refused; 4], "why a restore, a rehearsal, a hosted capture and a sanitized server are refused");
    assert_eq!(archives, [const { Vec::<u8>::new() }; 2], "archives that were begun");
    Ok(())
}
