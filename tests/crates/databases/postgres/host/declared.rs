use core::error::Error;
use std::collections::BTreeMap;
use std::path::PathBuf;

use futures::{StreamExt, TryStreamExt, stream};
use rstest::rstest;
use zirbana_docker::DockerError;
use zirbana_postgres::databases::{Effect, Refusal};
use zirbana_postgres::extensions::ExtensionChange;
use zirbana_postgres::hazards::{HazardKind, Renamed};
use zirbana_postgres::schema::catalog::Work;
use zirbana_postgres::schema::changes::{self, Blocks, Conflict};
use zirbana_postgres::{DatabaseSpec, PostgresError};
use zirbana_terminal::process::CommandError;

use super::{App, Folder, planned, unapproved};
use crate::fixtures::{hazards, renames, same, stated};

// --- [FIXTURES] ------------------------------------------------------------------------

const SCHEMAS: &str = "public|shop|old";

const EVERY_KIND: &str = "
CREATE SCHEMA shop;
CREATE DOMAIN shop.amount AS int DEFAULT 1201 CHECK (VALUE < 1201);
CREATE SEQUENCE shop.numbers INCREMENT BY 1201;
CREATE TYPE shop.parcel AS (code varchar(1201));
CREATE FUNCTION shop.ceiling() RETURNS int LANGUAGE sql RETURN 1201;
CREATE FUNCTION shop.touch() RETURNS trigger LANGUAGE plpgsql AS 'BEGIN RETURN NEW; END';
CREATE AGGREGATE shop.summed(int) (SFUNC = int4pl, STYPE = int, INITCOND = '1201');
CREATE AGGREGATE shop.distance(int) (
    SFUNC = int4pl, STYPE = int, FINALFUNC = int4abs, INITCOND = '1201', MSFUNC = int4pl, MINVFUNC = int4mi, MSTYPE = int, MFINALFUNC = int4abs, MINITCOND = '1201'
);
CREATE TABLE shop.orders (
    id bigint GENERATED ALWAYS AS IDENTITY (INCREMENT BY 1201) PRIMARY KEY,
    total int DEFAULT 1201,
    code varchar(1201),
    twice int GENERATED ALWAYS AS (total * 1201) STORED,
    CONSTRAINT small CHECK (total < 1201)
) WITH (autovacuum_vacuum_threshold = 1201);
ALTER TABLE shop.orders ALTER COLUMN total SET STATISTICS 1201;
COMMENT ON TABLE shop.orders IS 'up to 1201';
CREATE INDEX large ON shop.orders (total) WHERE total > 1201;
CREATE STATISTICS shop.spread ON id, total FROM shop.orders;
ALTER STATISTICS shop.spread SET STATISTICS 1201;
CREATE VIEW shop.recent AS SELECT id FROM shop.orders WHERE total < 1201;
CREATE MATERIALIZED VIEW shop.daily AS SELECT id FROM shop.orders WHERE total > 1201;
CREATE INDEX daily_id ON shop.daily (id);
CREATE TRIGGER touched BEFORE UPDATE ON shop.orders FOR EACH ROW WHEN (NEW.total > 1201) EXECUTE FUNCTION shop.touch();
CREATE RULE kept AS ON DELETE TO shop.orders WHERE OLD.total > 1201 DO INSTEAD NOTHING;
CREATE POLICY reading ON shop.orders USING (total < 1201);
";

const ORDERS: &str = "
CREATE TABLE orders (id bigint PRIMARY KEY, total int, code text);
CREATE VIEW recent AS SELECT id FROM orders;
CREATE FUNCTION touch() RETURNS trigger LANGUAGE plpgsql AS 'BEGIN RETURN NEW; END';
";

// --- [TESTS] ---------------------------------------------------------------------------

// --- [CHANGES]

#[tokio::test]
async fn a_comparison_states_what_each_change_blocks_and_how_long() -> Result<(), Box<dyn Error>> {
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
#[case::every_kind_of_object(
    EVERY_KIND,
    &[("1201", "1307")],
    "INSERT INTO shop.orders (total) VALUES (5), (7)",
    ("SELECT string_agg(total::text, ' ' ORDER BY total) FROM shop.orders", "5 7"),
    &[(HazardKind::AlterColumnType, "shop.orders.code"), (HazardKind::AlterColumnType, "shop.parcel.code")]
)]
#[case::every_kind_of_loss(
    "CREATE SCHEMA old; CREATE TABLE note (body text, extra text, size int); CREATE TABLE draft (body text); CREATE SEQUENCE ticket; CREATE SEQUENCE batch; CREATE TYPE mood AS ENUM ('good');",
    &[
        ("CREATE SCHEMA old;", ""),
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

#[rstest]
#[case::a_plain_one("", "")]
#[case::one_with_a_partition_of_its_own(
    " PARTITION BY RANGE (sold)",
    "CREATE TABLE archive_1 (id int CONSTRAINT given_1 NOT NULL, place int CONSTRAINT located_1 REFERENCES place, sold date CONSTRAINT dated_1 NOT NULL, CONSTRAINT own_1 PRIMARY KEY (id, sold));
     CREATE INDEX near_1 ON archive_1 (place); ALTER TABLE archive ATTACH PARTITION archive_1 FOR VALUES FROM ('2025-01-01') TO ('2026-01-01');"
)]
#[tokio::test]
async fn a_partition_attached_by_hand_keeps_its_names_when_the_folder_detaches_it(#[case] partitioning: &str, #[case] parts: &str) -> Result<(), Box<dyn Error>> {
    const SALES: &str =
        "CREATE TABLE place (id int PRIMARY KEY); CREATE TABLE sale (id int NOT NULL, place int REFERENCES place, sold date NOT NULL, PRIMARY KEY (id, sold)) PARTITION BY RANGE (sold);
        CREATE INDEX by_place ON sale (place);";
    const HELD: &str = "SELECT string_agg(named::text, E'\\n' ORDER BY named::text) FROM (
            SELECT conrelid::regclass::text AS held, conname::text, pg_get_constraintdef(oid) FROM pg_constraint UNION ALL SELECT tablename::text, indexname::text, indexdef FROM pg_indexes
        ) named WHERE starts_with(held, 'archive')";
    let archive = format!(
        "CREATE TABLE archive (id int CONSTRAINT given NOT NULL, place int CONSTRAINT located REFERENCES place, sold date CONSTRAINT dated NOT NULL,
            CONSTRAINT own PRIMARY KEY (id, sold)){partitioning}; CREATE INDEX near ON archive (place); {parts}"
    );
    let apart = Folder::new(&format!("{SALES} {archive}"));
    let app = App::declaring(&Folder::new(SALES)).await?;
    let attached = "ALTER TABLE sale ATTACH PARTITION archive FOR VALUES FROM ('2025-01-01') TO ('2026-01-01'); INSERT INTO place VALUES (1); INSERT INTO sale VALUES (7, 1, '2025-05-01')";
    app.execute(format!("SET ROLE {}; {archive} RESET ROLE", app.roles.owner)).await?;
    let held = app.value::<String>(HELD).await?;
    app.execute(format!("SET ROLE {}; {attached}; RESET ROLE", app.roles.owner)).await?;
    app.reconcile(app.with(&apart)).await?;
    let rows = "SELECT concat_ws(' ', (SELECT count(*) FROM sale), (SELECT string_agg(id::text, ' ') FROM archive))";
    assert_eq!((app.value::<String>(rows).await?.as_str(), app.left(app.with(&apart)).await?), ("0 7", None), "rows of the table and those of the former partition, and a second plan");
    assert_eq!(app.value::<String>(HELD).await?, held, "constraints and indexes of the former partition, and those it had before somebody attached it");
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
    let zoned = |folder| DatabaseSpec { settings: &settings, ..app.with(folder) };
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
        let indexes = app.server().outdated_indexes(&app.name, updates).await?;
        Ok::<_, PostgresError>(indexes.into_iter().map(|index| (index.name, index.extensions)).collect::<Vec<_>>())
    };
    app.reconcile(app.with(&folder)).await?;
    let by_words = [("by_words".to_owned(), vec!["pg_trgm".to_owned()])];
    let update = ExtensionChange { name: "pg_trgm".to_owned(), installed: Some("1.5".to_owned()), version: "1.6".to_owned(), is_dependency: false };
    assert_eq!((outdated(&[]).await?, outdated(&[update]).await?), (vec![], by_words.to_vec()), "indexes made after their extension, now and after its update");
    app.reconcile(DatabaseSpec { extensions: &updated, ..app.with(&folder) }).await?;
    app.execute("ALTER INDEX by_words SET (fastupdate = off)").await?;
    assert_eq!(outdated(&[]).await?, by_words, "the index once its extension was updated, and after a change that rebuilds nothing");
    app.server().rebuild_indexes(&app.name, &["by_words".to_owned()]).await?;
    assert_eq!(outdated(&[]).await?, [], "the index after its rebuild");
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
        ("60.sql", "ALTER DATABASE NAME SET timezone = 'Asia/Tehran';", &[("ALTER DATABASE NAME SET", Effect::Settings)]),
        ("it's.sql", "GRANT SELECT ON note TO PUBLIC; REVOKE ALL ON FUNCTION fill() FROM PUBLIC; ALTER DEFAULT PRIVILEGES GRANT SELECT ON TABLES TO PUBLIC;", &[
            ("GRANT SELECT ON note TO PUBLIC", Effect::Privileges),
            ("REVOKE ALL ON FUNCTION fill() FROM PUBLIC", Effect::Privileges),
            ("ALTER DEFAULT PRIVILEGES GRANT SELECT ON TABLES TO PUBLIC", Effect::Privileges),
        ]),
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
