use core::error::Error;
use std::collections::BTreeMap;
use std::path::PathBuf;

use futures::{StreamExt, TryStreamExt, stream};
use rstest::rstest;
use zirbana_docker::DockerError;
use zirbana_postgres::databases::{Acquisition, Contents, Effect, Refusal};
use zirbana_postgres::extensions::ExtensionChange;
use zirbana_postgres::hazards::{HazardKind, Renamed};
use zirbana_postgres::installation::{ADMINISTRATOR, RoleNames};
use zirbana_postgres::schema::Desired;
use zirbana_postgres::schema::catalog::Work;
use zirbana_postgres::schema::changes::{self, Blocks, Conflict};
use zirbana_postgres::{Connection, DatabaseSpec, Hosting, PostgresError, Server, ServerSpec};
use zirbana_postgres_tests::{SharedServer, replicated_server, stated};
use zirbana_terminal::process::CommandError;

use super::{Administrator, App, Folder, hazards, left, planned, renames, same, unapproved};

// --- [TESTS] ---------------------------------------------------------------------------

// --- [CHANGES]

#[tokio::test]
async fn a_comparison_states_what_each_change_blocks_and_how_long() -> Result<(), Box<dyn Error>> {
    const ORDERS: &str = "
CREATE TABLE orders (id bigint PRIMARY KEY, total int, code text);
CREATE VIEW recent AS SELECT id FROM orders;
CREATE FUNCTION touch() RETURNS trigger LANGUAGE plpgsql AS 'BEGIN RETURN NEW; END';
";
    let app = App::declaring(&Folder::new(ORDERS)).await?;
    let effect = |relation: &str, blocks, work| changes::Effect { relation: relation.to_owned(), blocks, work, .. };
    let orders = |blocks, work| effect("public.orders", blocks, work);
    let edits = [
        ("ALTER TABLE orders ADD COLUMN note text;", vec![orders(Blocks::ReadsAndWrites, Work::Definition)]),
        ("ALTER TABLE orders ADD COLUMN drawn float DEFAULT random();", vec![orders(Blocks::ReadsAndWrites, Work::Rewrite)]),
        ("ALTER TABLE orders ALTER COLUMN total TYPE bigint;", vec![orders(Blocks::ReadsAndWrites, Work::Rewrite)]),
        ("ALTER TABLE orders ADD CONSTRAINT single EXCLUDE USING btree (code WITH =);", vec![orders(Blocks::ReadsAndWrites, Work::Build)]),
        ("ALTER TABLE orders ADD CONSTRAINT positive CHECK (total > 0);", vec![orders(Blocks::ReadsAndWrites, Work::Definition), orders(Blocks::Nothing, Work::Scan)]),
        ("CREATE INDEX by_code ON orders (code);", vec![orders(Blocks::Nothing, Work::Build)]),
        ("CREATE TRIGGER touched BEFORE UPDATE ON orders FOR EACH ROW EXECUTE FUNCTION touch();", vec![orders(Blocks::Writes, Work::Definition)]),
        ("CREATE TABLE line (id bigint REFERENCES orders);", vec![orders(Blocks::Writes, Work::Definition)]),
        ("CREATE FUNCTION twice(int) RETURNS int LANGUAGE sql RETURN $1 * 2;", vec![]),
        ("CREATE MATERIALIZED VIEW daily AS SELECT id FROM orders;", vec![effect("public.daily", Blocks::Nothing, Work::Build)]),
    ];
    let proposed = stream::iter(&edits).map(async |(edit, _)| {
        let folder = Folder { allowed: hazards(&[(HazardKind::AlterColumnType, "public.orders.total")]), ..Folder::new(&format!("{ORDERS}{edit}")) };
        let proposal = app.proposed(app.with(&folder)).await?.ok_or_else(|| format!("no change for {edit}"))?;
        Ok::<_, Box<dyn Error>>((*edit, proposal.effects().map(|effect| changes::Effect { bytes: None, ..effect.clone() }).collect::<Vec<_>>()))
    });
    assert_eq!(proposed.buffered(4).try_collect::<Vec<_>>().await?, edits, "what each edit blocks, and the work it does meanwhile");
    Ok(())
}

#[rstest]
#[case::every_kind_of_loss(
    "CREATE SCHEMA old; CREATE TYPE parcel AS (code varchar(9)); CREATE TABLE note (body text, extra text, size int); CREATE INDEX by_body ON note (body);
        CREATE TABLE draft (body text); CREATE SEQUENCE ticket; CREATE SEQUENCE batch; CREATE TYPE mood AS ENUM ('good');",
    &[
        ("CREATE SCHEMA old;", ""),
        ("varchar(9)", "varchar(7)"),
        ("(body);", "(body DESC);"),
        ("extra text, size int", "size smallint"),
        ("CREATE TABLE draft (body text); CREATE SEQUENCE ticket;", ""),
        ("batch; CREATE TYPE mood AS ENUM ('good');", "batch MAXVALUE 3;"),
    ],
    "INSERT INTO note VALUES ('kept', 'lost', 7); INSERT INTO draft VALUES ('lost'); SELECT setval('batch', 5)",
    ("SELECT string_agg(concat_ws(' ', body, size), ',') FROM note", "kept 7"),
    &[
        (HazardKind::DropSchema, "old"),
        (HazardKind::DropTable, "public.draft"),
        (HazardKind::DropColumn, "public.note.extra"),
        (HazardKind::DropSequence, "public.ticket"),
        (HazardKind::DropType, "public.mood"),
        (HazardKind::AlterColumnType, "public.note.size"),
        (HazardKind::AlterColumnType, "public.parcel.code"),
        (HazardKind::RestartSequence, "public.batch"),
    ]
)]
#[case::a_name_no_release_waits_for(
    "CREATE TABLE note (id int PRIMARY KEY, body text NOT NULL); CREATE INDEX by_text ON note (body); CREATE VIEW page AS SELECT body AS text FROM note;",
    &[("body", "remark")],
    "INSERT INTO note VALUES (1, 'kept')",
    ("SELECT concat_ws(' ', to_jsonb(note) ->> 'body', to_jsonb(note) ->> 'remark') FROM note", "kept"),
    _,
    &[("public.note.body", same("remark"))]
)]
#[tokio::test]
async fn a_change_cut_at_each_statement_names_its_losses_keeps_its_rows_and_ends_as_the_second_folder_alone(
    #[case] first: &str,
    #[case] edits: &[(&str, &str)],
    #[case] rows: &str,
    #[case] kept: (&str, &str),
    #[case(default(&[]))] losses: &[(HazardKind, &str)],
    #[case(default(&[]))] renamed: &[(&str, Renamed)],
) -> Result<(), Box<dyn Error>> {
    const SCHEMAS: &str = "public|old";
    let app = App::new("tests")?;
    let alone = app.beside("tests");
    let (losses, second) = (hazards(losses), edits.iter().fold(first.to_owned(), |sql, (former, next)| sql.replace(former, next)));
    let folder = Folder { allowed: losses.clone(), renames: renames(renamed)?, ..Folder::new(&second) };
    app.reconcile(app.with(&Folder::new(first))).await?;
    app.execute(rows).await?;
    for denied in [losses.clone(), losses.first().cloned().into_iter().collect()] {
        let withheld = Folder { allowed: &losses - &denied, ..folder.clone() };
        assert_eq!(unapproved(app.left(app.with(&withheld)).await)?, denied, "losses named without their approval");
    }
    let stands = async |state: &str| {
        let (query, kept) = kept;
        assert_eq!(app.value::<String>(query).await?, kept, "rows after {state}");
        Ok::<_, Box<dyn Error>>(())
    };
    let spec = app.server_spec(app.with(&folder));
    let plan = planned(&app.server(), &spec).await?;
    app.cut_at_each_statement(async || app.apply(&plan, |_| ()).await, &stands).await?;
    stands("the whole change").await?;
    assert_eq!(app.left(app.with(&folder)).await?, None, "a second plan");
    alone.reconcile(alone.with(&Folder::new(&second))).await?;
    assert_eq!(app.definition(SCHEMAS).await?, alone.definition(SCHEMAS).await?, "what pg_dump reads after the change or of the second folder alone");
    Ok(())
}

#[tokio::test]
async fn an_unchanged_folder_compares_nothing_until_somebody_changes_the_database_by_hand() -> Result<(), Box<dyn Error>> {
    let formats = [("TimeZone", "Asia/Tehran"), ("DateStyle", "SQL, DMY"), ("IntervalStyle", "iso_8601"), ("bytea_output", "escape")];
    let app = App { settings: stated(&formats), ..App::new("tests")? };
    let sql = r"CREATE TABLE event (at timestamptz DEFAULT '2026-02-03 00:00+00', day date DEFAULT '2026-02-03', span interval DEFAULT '1 day 2 hours', raw bytea DEFAULT '\xdead');";
    let [first, reworded] = [sql.to_owned(), format!("{sql} -- the same table")].map(|sql| Folder::new(&sql));
    app.reconcile(app.with(&first)).await?;
    app.execute("CREATE SEQUENCE counted; DROP SEQUENCE counted; INSERT INTO event DEFAULT VALUES").await?;
    assert_eq!(app.left(app.with(&first)).await?, None, "a plan after new rows");
    let proposal = app.proposed(app.with(&reworded)).await?.ok_or("the reworded folder was not compared")?;
    assert_eq!(proposal.steps, [], "steps to the same table in other words");
    app.execute("ALTER TABLE event ADD COLUMN note text").await?;
    assert_eq!(unapproved(app.left(app.with(&first)).await)?, hazards(&[(HazardKind::DropColumn, "public.event.note")]), "a column added by hand");
    Ok(())
}

#[tokio::test]
async fn a_change_reads_every_value_in_the_formats_its_own_plan_gives_the_database() -> Result<(), Box<dyn Error>> {
    const HELD: &str = "SELECT concat_ws(' ', to_char(due AT TIME ZONE 'UTC', 'MM-DD HH24:MI'), to_char(at AT TIME ZONE 'UTC', 'MM-DD HH24:MI'), to_char(day, 'MM-DD'), (SELECT to_char(day, \
        'MM-DD') FROM dated)) FROM visit";
    const SLOT: &str = "CREATE TABLE slot (at timestamptz) PARTITION BY RANGE (at);";
    let first = Folder::new(&format!("{SLOT} CREATE TABLE visit (at timestamp, day text, due timestamptz DEFAULT '2026-01-02');"));
    let second = Folder {
        allowed: hazards(&[(HazardKind::AlterColumnType, "public.visit.at"), (HazardKind::AlterColumnType, "public.visit.day")]),
        ..Folder::new(&format!(
            "{SLOT} CREATE TABLE slot_day PARTITION OF slot FOR VALUES FROM ('2026-01-02') TO ('2026-01-03');
             CREATE TABLE visit (at timestamptz, day date, due timestamptz DEFAULT '2026-01-02'); CREATE MATERIALIZED VIEW dated AS SELECT at::date AS day FROM visit;"
        ))
    };
    let (app, settings) = (App::declaring(&first).await?, stated(&[("TimeZone", "Asia/Tehran"), ("DateStyle", "SQL, DMY")]));
    let zoned = |folder| app.creating(Contents { settings: &settings, ..app.declared(folder) });
    app.reconcile(zoned(&first)).await?;
    assert_eq!(app.left(zoned(&first)).await?, None, "a plan of the same folder in its new time zone");
    app.execute("INSERT INTO visit VALUES ('2026-01-02', '03/02/2026')").await?;
    app.reconcile(zoned(&second)).await?;
    assert_eq!(app.value::<String>(HELD).await?, "01-01 20:30 01-01 20:30 02-03 01-02", "the default, the converted columns and the materialized view");
    Ok(app.execute("INSERT INTO slot VALUES ('2026-01-01 20:30+00'), ('2026-01-02 20:29+00')").await?)
}

// --- [EXTENSIONS]

#[tokio::test]
async fn tables_an_extension_manages_outlive_every_change_and_their_namesakes_leave_by_name() -> Result<(), Box<dyn Error>> {
    const PARENT: &str = r#"CREATE TABLE "Trips" (n bigint NOT NULL) PARTITION BY RANGE (n);"#;
    const OWN: &str = "CREATE TABLE trips (n bigint NOT NULL) PARTITION BY RANGE (n); CREATE TABLE trips_rest PARTITION OF trips DEFAULT;";
    const NAMESAKES: &str = r#"CREATE TABLE trips_p10 PARTITION OF trips FOR VALUES FROM (10) TO (20); CREATE TABLE "q_upload receipts" (id bigint); CREATE TABLE template_public_trips (n bigint);"#;
    const MANAGED: &str = r#"
        SELECT string_agg(concat_ws(' ', c.oid, c.oid::regclass, pg_get_expr(c.relpartbound, c.oid)), ', ' ORDER BY c.oid)
        FROM pg_class c LEFT JOIN pg_inherits ON inhrelid = c.oid
        WHERE inhparent IN ('"Trips"'::regclass, 'pgmq."q_upload receipts"'::regclass, 'pgmq."a_upload receipts"'::regclass) OR c.oid = to_regclass('"template_public_Trips"')"#;
    const KEPT: &str = r#"
        SELECT array_agg(held ORDER BY held) FROM (SELECT n * 10 + zone FROM "Trips" UNION ALL SELECT count(*) FROM pgmq."q_upload receipts" UNION ALL SELECT count(*) FROM pgmq."a_upload receipts"
        UNION ALL SELECT count(to_regclass('trips'))) counted(held)"#;
    let app = App { extensions: ["pg_partman", "pgmq"].map(|name| (name.to_owned(), None)).into(), ..App::new("tests")? };
    app.reconcile(app.with(&Folder::new(&format!("{PARENT}{OWN}{NAMESAKES}")))).await?;
    let managing = format!(
        r#"GRANT ALL ON part_config, part_config_sub TO {0}; SET ROLE {0}; SELECT create_partition('public.Trips', 'n', '10', p_premake := 2); RESET ROLE;
           REVOKE ALL ON part_config, part_config_sub FROM {0};
           SELECT pgmq.create_partitioned('Upload Receipts', '10', '100'); SELECT pgmq.send('Upload Receipts', '{{}}');
           SELECT pgmq.archive('Upload Receipts', id) FROM pgmq.send('Upload Receipts', '{{}}') AS id;
           INSERT INTO "Trips" VALUES (13), (700); INSERT INTO trips VALUES (13), (700)"#,
        app.roles.owner
    );
    app.execute(managing).await?;
    let (managed, own_rows) = (async || app.value::<String>(MANAGED).await, async || app.value::<Vec<i64>>("SELECT array_agg(n ORDER BY n) FROM trips").await);
    let before = managed().await?;
    assert!(before.contains("template_public_Trips"), "no template beside its namesake: {before}");

    let zoned = format!(r#"{PARENT} ALTER TABLE "Trips" ADD COLUMN zone int NOT NULL DEFAULT 3;"#);
    let namesakes = hazards(&[r#"public."q_upload receipts""#, "public.template_public_trips", "public.trips_p10"].map(|table| (HazardKind::DropTable, table)));
    let refused = app.reconcile(app.with(&Folder::new(&format!("{zoned}{OWN}")))).await;
    assert_eq!((unapproved(refused)?, own_rows().await?), (namesakes.clone(), vec![13, 700]), "tables that need approval, and rows of the app before it");
    app.reconcile(app.with(&Folder { allowed: namesakes.clone(), ..Folder::new(&format!("{zoned}{OWN}")) })).await?;
    assert_eq!((managed().await?, own_rows().await?), (before.clone(), vec![700]), "managed tables and rows of the app after the approval");
    let refused = app.reconcile(app.with(&Folder { allowed: namesakes, ..Folder::new("") })).await;
    let is_parent = matches!(&refused, Err(PostgresError::Conflict { conflict: deref!(Conflict::Dependent { object, .. }), .. }) if object.path == r#"public."Trips""#);
    assert!(is_parent, "{refused:?} for the parent of managed partitions");
    let own = hazards(&["public.trips", "public.trips_rest"].map(|table| (HazardKind::DropTable, table)));
    app.reconcile(app.with(&Folder { allowed: own, ..Folder::new(&zoned) })).await?;
    assert_eq!(managed().await?, before, "the managed tables, their identity and their bounds");
    assert_eq!(app.value::<Vec<i64>>(KEPT).await?, [0, 1, 1, 133, 7_003], "the table of the app, both messages and the managed rows with their new column");
    Ok(())
}

#[tokio::test]
async fn an_index_from_before_an_update_of_its_extension_is_listed_until_it_is_rebuilt() -> Result<(), Box<dyn Error>> {
    let folder = Folder::new("CREATE TABLE note (id int PRIMARY KEY, body text); CREATE INDEX by_words ON note USING gin (body gin_trgm_ops);");
    let app = App { extensions: [("pg_trgm".to_owned(), Some("1.5".to_owned()))].into(), ..App::new("tests")? };
    let updated = [("pg_trgm".to_owned(), None)].into();
    let outdated = async |updates: &[ExtensionChange]| {
        let indexes = app.server().outdated_indexes(&app.name, updates).await?.map_or_default(|outdated| outdated.indexes);
        Ok::<_, PostgresError>(indexes.into_iter().map(|index| (index.name, index.extensions)).collect::<Vec<_>>())
    };
    app.reconcile(app.with(&folder)).await?;
    let by_words = [("by_words".to_owned(), vec!["pg_trgm".to_owned()])];
    let update = ExtensionChange { name: "pg_trgm".to_owned(), installed: Some("1.5".to_owned()), version: "1.6".to_owned(), is_dependency: false };
    assert_eq!((outdated(&[]).await?, outdated(&[update]).await?), (vec![], by_words.to_vec()), "indexes made after their extension, now and after its update");
    app.reconcile(app.creating(Contents { extensions: &updated, ..app.declared(&folder) })).await?;
    app.execute("ALTER INDEX by_words SET (fastupdate = off)").await?;
    assert_eq!(outdated(&[]).await?, by_words, "the index once its extension was updated, and after a change that rebuilds nothing");
    app.server().rebuild_indexes(&app.name, &["by_words".to_owned()]).await?;
    assert_eq!(outdated(&[]).await?, [], "the index after its rebuild");
    Ok(())
}

#[tokio::test]
async fn a_new_database_gets_its_schema_where_the_template_belongs_to_the_supplier() -> Result<(), Box<dyn Error>> {
    let (app, folder) = (App::new("tests")?.administered_by(Administrator::Supplied).await?, Folder::new("CREATE TABLE note (body text);"));
    app.reconcile(app.with(&folder)).await?;
    assert_eq!(app.left(app.with(&folder)).await?, None, "the plan of a database whose administrator owns neither its template nor the schema `public` there");
    Ok(())
}

// --- [REFUSALS]

#[tokio::test]
async fn a_folder_postgresql_refuses_leaves_the_schema_and_is_told_the_reason() -> Result<(), Box<dyn Error>> {
    let first = Folder::new("CREATE TABLE note (body text);");
    let app = App::declaring(&first).await?;
    let refused = app.reconcile(app.with(&Folder::new("CREATE TABLE note (body missing_type);"))).await;
    let diagnostic = match &refused {
        Err(PostgresError::Docker(deref!(DockerError::Exited { source: CommandError { diagnostic, .. }, .. }))) => diagnostic.as_str(),
        _ => "",
    };
    assert!(diagnostic.contains("missing_type"), "{refused:?} for a type that nobody declares");
    assert_eq!(app.left(app.with(&first)).await?, None, "the plan of the first folder after the refusal");
    Ok(())
}

#[tokio::test]
async fn a_folder_that_declares_a_schema_of_the_library_is_refused() -> Result<(), Box<dyn Error>> {
    let app = App::new("tests")?;
    let refused = app.left(app.with(&Folder::new("CREATE SCHEMA observed;"))).await;
    let is_named = matches!(&refused, Err(PostgresError::Conflict { conflict: deref!(Conflict::Reserved(schemas)), .. }) if schemas.first() == "observed");
    assert!(is_named, "{refused:?} for a schema that the server reserves");
    Ok(())
}

#[tokio::test]
async fn a_schema_is_compared_by_an_image_of_the_same_major_version_alone() -> Result<(), Box<dyn Error>> {
    let (current, folder) = (SharedServer::of_this_run()?, Folder::new("CREATE TABLE note (body text);"));
    let app = App::on(&SharedServer::of_the_oldest_version()?, "tests").administered_by(Administrator::Supplied).await?;
    let schema = Some(Desired::Declared(folder.declaration(current.evaluation())));
    let refused = app.left(app.creating(Contents { schema, ..app.contents() })).await;
    assert!(matches!(&refused, Err(PostgresError::Refused { reason, .. }) if reason.contains("runs on PostgreSQL 18")), "{refused:?} for a server older than its image");
    Ok(())
}

#[tokio::test]
async fn a_standby_takes_no_change_of_a_schema() -> Result<(), Box<dyn Error>> {
    let ([_, standby], shared, folder) = (replicated_server()?, SharedServer::of_this_run()?, Folder::new("CREATE TABLE note (body text);"));
    let (roles, schema) = (RoleNames::single(ADMINISTRATOR), Some(Desired::Declared(folder.declaration(shared.evaluation()))));
    let database = DatabaseSpec { name: ADMINISTRATOR, roles: &roles, acquisition: Acquisition::Contents(Contents { schema, .. }), .. };
    let spec = ServerSpec { databases: vec![database], credentials: [(ADMINISTRATOR, shared.password)].into(), .. };
    let server = Server { administrator: Connection { port: standby, password: shared.password, .. }, hosting: Hosting::Managed, ..*shared.server("tests") };
    let refused = left(&server, &spec).await;
    assert!(matches!(&refused, Err(PostgresError::Refused { reason, .. }) if reason.contains("stands on a standby")), "{refused:?} for a server that follows another");
    Ok(())
}

#[tokio::test]
async fn a_statement_with_an_effect_no_catalog_holds_is_refused_by_its_file_before_and_after_the_first_schema() -> Result<(), Box<dyn Error>> {
    const DECLARING: &str =
        "CREATE SEQUENCE ticket; CREATE TABLE note (body text); CREATE TABLE shape AS SELECT body FROM note WITH NO DATA; CREATE TEMP TABLE draft (n int); INSERT INTO draft VALUES (1);
        CREATE FUNCTION fill() RETURNS void BEGIN ATOMIC INSERT INTO note VALUES ('filled'); END;";
    const EFFECTS: [(&str, &str, &[(&str, Effect)]); 8] = [
        ("05.sql", "SELECT setval('ticket', 7);", &[("SELECT setval('public.ticket', 7)", Effect::Rows)]),
        ("10.sql", "/* a\ncomment */\nINSERT INTO note\nVALUES ('new');", &[("/* a comment */ INSERT INTO note VALUES ('new')", Effect::Rows)]),
        ("20.sql", "UPDATE note SET body = 'changed';\nDELETE FROM note; ALTER TABLE note DISABLE TRIGGER USER; TRUNCATE note", &[
            ("UPDATE note SET body = 'changed'", Effect::Rows),
            ("DELETE FROM note", Effect::Rows),
            ("TRUNCATE note", Effect::Rows),
        ]),
        ("30.sql", "DO $$ BEGIN PERFORM fill(); PERFORM fill(); END $$;", &[("DO $$ BEGIN PERFORM fill(); PERFORM fill(); END $$", Effect::Rows)]),
        ("40.sql", "CREATE TABLE copied AS SELECT 'row' AS body;", &[("CREATE TABLE copied AS SELECT 'row' AS body", Effect::Rows)]),
        ("50.sql", "GRANT CONNECT ON DATABASE NAME TO PUBLIC;", &[("GRANT ON DATABASE NAME", Effect::Privileges)]),
        ("it's.sql", "GRANT SELECT ON note TO PUBLIC; REVOKE ALL ON FUNCTION fill() FROM PUBLIC; ALTER DEFAULT PRIVILEGES GRANT SELECT ON TABLES TO PUBLIC;", &[
            ("GRANT SELECT ON note TO PUBLIC", Effect::Privileges),
            ("REVOKE ALL ON FUNCTION fill() FROM PUBLIC", Effect::Privileges),
            ("ALTER DEFAULT PRIVILEGES GRANT SELECT ON TABLES TO PUBLIC", Effect::Privileges),
        ]),
        ("later/60.SQL", "ALTER DATABASE NAME SET timezone = 'Asia/Tehran';", &[("ALTER DATABASE NAME SET", Effect::Settings)]),
    ];
    let app = App::new("tests")?;
    let plain = Folder { files: BTreeMap::from([("00.sql".into(), DECLARING.as_bytes().to_vec())]), .. };
    let writing = EFFECTS.map(|(path, sql, _)| (PathBuf::from(path), sql.replace("NAME", &app.name).into_bytes()));
    let whole = Folder { files: plain.files.clone().into_iter().chain(writing).collect(), .. };
    let refusals = EFFECTS.iter().flat_map(|(path, _, effects)| effects.iter().map(move |(statement, effect)| (path, statement, *effect)));
    let refusals = refusals.map(|(path, statement, effect)| Refusal::SchemaStatement { path: path.into(), statement: statement.replace("NAME", &app.name), effect }).collect::<Vec<_>>();
    let refused = async || match app.reconcile(app.with(&whole)).await {
        Err(PostgresError::Independent(failures)) => {
            let reasons = failures.into_iter().map(|failure| if let PostgresError::Refusal { reason, .. } = failure { Ok(reason) } else { Err(failure) });
            reasons.collect::<Result<Vec<_>, _>>().map_err(Box::<dyn Error>::from)
        }
        other => Err(format!("{other:?} for a folder that writes").into()),
    };
    assert_eq!(refused().await?, refusals, "statements of the first schema");
    app.reconcile(app.with(&plain)).await?;
    assert_eq!(app.left(app.with(&plain)).await?, None, "a plan of the statements a catalog holds");
    assert_eq!(refused().await?, refusals, "statements of a later schema");
    assert_eq!(app.left(app.with(&plain)).await?, None, "the plan after the refusal");
    Ok(())
}
