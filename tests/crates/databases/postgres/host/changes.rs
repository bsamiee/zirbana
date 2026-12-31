use core::error::Error;
use std::collections::{BTreeMap, BTreeSet};

use futures::stream::{self, StreamExt};
use itertools::{Itertools, chain};
use nonempty_collections::nev;
use rstest::rstest;
use zirbana_postgres::hazards::{Hazard, HazardKind};
use zirbana_postgres::schema::catalog::{Catalog, Compatibility, Kind, Obstacle, Reason, Scope, Work};
use zirbana_postgres::schema::changes::{Changes, Conflict, Disposition, Mode, Retention, Step};
use zirbana_postgres::schema::execution::Limits;
use zirbana_postgres_tests::{Database, SharedServer, both};

use crate::fixtures::{hazards, id};

// --- [FIXTURES] ------------------------------------------------------------------------

async fn holding(server: &SharedServer, sql: &str) -> Result<Database, sqlx::Error> {
    let database = server.database("schema").await?;
    database.execute(sql).await.map(|()| database)
}

async fn converge(live: &Database, second: &str) -> Result<Changes, Box<dyn Error>> {
    let alone = holding(&live.server, second).await?;
    let changes = live.catalog().await?.changes(&alone.catalog().await?, &Retention { .. })?;
    live.run(&changes.steps, Limits { .. }).await.map_err(|failure| format!("{failure} in {changes}"))?;
    let (held, declared) = both(live.definition("public|shop"), alone.definition("public|shop")).await?;
    assert_eq!(held, declared, "what pg_dump reads after {changes}, or of the second schema alone");
    Ok(changes)
}

// --- [TESTS] ---------------------------------------------------------------------------

// --- [RESULTS]

#[rstest]
#[case::a_type_and_a_routine_that_a_view_reads(
    "CREATE TYPE mood AS ENUM ('good', 'bad'); CREATE TABLE note (feeling mood); CREATE FUNCTION rated() RETURNS int RETURN 1; CREATE VIEW page AS SELECT feeling, rated() AS stars FROM note",
    &[("'good', 'bad'", "'best', 'good', 'fine', 'bad'"), ("int RETURN 1", "bigint RETURN 2")],
    "INSERT INTO note VALUES ('bad')"
)]
#[case::a_column_under_views_and_a_materialized_view(
    "CREATE TABLE note (size int); CREATE INDEX by_size ON note (size); CREATE VIEW page AS SELECT size FROM note; CREATE VIEW front AS SELECT size FROM page;
        CREATE MATERIALIZED VIEW total AS SELECT sum(size) AS size FROM page; CREATE UNIQUE INDEX one ON total (size)",
    &[("size int", "size bigint")],
    "INSERT INTO note VALUES (7)",
    &[(HazardKind::AlterColumnType, "public.note.size")]
)]
#[case::a_materialized_view_that_others_read(
    "CREATE TABLE sale (n int); CREATE MATERIALIZED VIEW daily AS SELECT n FROM sale; CREATE INDEX by_n ON daily (n); COMMENT ON MATERIALIZED VIEW daily IS 'sales';
        CREATE VIEW page AS SELECT n FROM daily; CREATE MATERIALIZED VIEW weekly AS SELECT n FROM daily",
    &[("daily AS SELECT n FROM sale", "daily WITH (fillfactor = 80) AS SELECT n FROM sale WHERE n > 0"), ("CREATE VIEW page", "CREATE INDEX down ON daily (n DESC); CREATE VIEW page")],
    "INSERT INTO sale VALUES (1)"
)]
#[case::a_table_that_leaves_its_parent(
    "CREATE TABLE asset (id int, note text NOT NULL, CHECK (id > 0)); CREATE TABLE photo (width int) INHERITS (asset); CREATE TABLE scan (dpi int) INHERITS (photo)",
    &[("photo (width int) INHERITS (asset)", "photo (id int, width int)")],
    "INSERT INTO photo VALUES (7, 'lost', 3)",
    &[(HazardKind::DropColumn, "public.photo.note")]
)]
#[case::a_table_that_leaves_one_of_two_parents(
    "CREATE TABLE asset (id int, note text); CREATE TABLE dated (id int, taken date); CREATE TABLE photo () INHERITS (asset, dated)",
    &[("(asset, dated)", "(dated)")],
    "INSERT INTO photo VALUES (7, 'lost', '2026-05-01')",
    &[(HazardKind::DropColumn, "public.photo.note")]
)]
#[case::partitions_with_other_bounds_and_one_that_stands_alone(
    "CREATE TABLE sale (id int, sold date) PARTITION BY RANGE (sold); CREATE INDEX by_id ON sale (id); CREATE TABLE former PARTITION OF sale FOR VALUES FROM ('2025-01-01') TO ('2026-01-01');
        CREATE TABLE year PARTITION OF sale FOR VALUES FROM ('2026-01-01') TO ('2027-01-01')",
    &[
        ("former PARTITION OF sale FOR VALUES FROM ('2025-01-01') TO ('2026-01-01')", "former (id int, sold date)"),
        ("TO ('2027-01-01')", "TO ('2026-07-01'); CREATE TABLE half PARTITION OF sale FOR VALUES FROM ('2026-07-01') TO ('2027-01-01')"),
    ],
    "INSERT INTO sale VALUES (7, '2025-05-01'), (8, '2026-05-01')"
)]
#[case::parts_with_other_names(
    "CREATE FUNCTION touch() RETURNS trigger LANGUAGE plpgsql AS 'BEGIN RETURN NEW; END';
        CREATE TABLE note (id int CONSTRAINT key_1 PRIMARY KEY, size int CONSTRAINT set_1 NOT NULL CONSTRAINT one_1 UNIQUE, place serial, CONSTRAINT lowest_1 CHECK (size > 0));
        CREATE INDEX size_1 ON note (size); COMMENT ON INDEX size_1 IS 'kept'; CREATE STATISTICS both_1 ON id, size FROM note; CREATE POLICY own_1 ON note USING (size > 1);
        CREATE TRIGGER touched_1 BEFORE UPDATE ON note FOR EACH ROW EXECUTE FUNCTION touch();
        CREATE RULE quiet_1 AS ON DELETE TO note DO INSTEAD NOTHING; ALTER TABLE note REPLICA IDENTITY USING INDEX key_1",
    &[
        ("_1", "_2"),
        ("CREATE TABLE", "CREATE SEQUENCE place_2 AS int; CREATE TABLE"),
        ("place serial", "place int NOT NULL DEFAULT nextval('place_2')"),
        ("COMMENT", "ALTER SEQUENCE place_2 OWNED BY note.place; COMMENT"),
    ],
    "INSERT INTO note (id, size) VALUES (1, 2)"
)]
#[case::a_not_null_that_a_child_names_its_own_way(
    "CREATE TABLE asset (id int CONSTRAINT set_1 NOT NULL); CREATE TABLE photo (id int CONSTRAINT own NOT NULL); ALTER TABLE photo INHERIT asset",
    &[("set_1", "set_2")],
    "INSERT INTO photo VALUES (1)"
)]
#[case::indexes_that_exchange_their_names(
    "CREATE TABLE note (id int, size int); CREATE INDEX one ON note (id); CREATE INDEX two ON note (size)",
    &[("INDEX one", "INDEX three"), ("INDEX two", "INDEX one"), ("INDEX three", "INDEX two")],
    "INSERT INTO note VALUES (1, 2)"
)]
#[case::names_that_pass_to_objects_of_another_kind(
    "CREATE TABLE note (id int); CREATE TABLE tag (id int UNIQUE); CREATE VIEW page AS SELECT 1 AS one",
    &[("TABLE note (id int)", "VIEW note AS SELECT 1 AS id"), (" UNIQUE);", "); CREATE INDEX tag_id_key ON tag (id);"), ("VIEW page AS SELECT 1 AS one", "TABLE page (one int)")],
    "INSERT INTO tag VALUES (1)",
    &[(HazardKind::DropTable, "public.note")]
)]
#[case::constraints_that_await_their_validation(
    "CREATE TABLE note (id int, size int); ALTER TABLE note ADD CONSTRAINT given NOT NULL id NOT VALID, ADD CONSTRAINT lowest CHECK (size > 0) NOT VALID",
    &[(" NOT VALID", "")],
    "INSERT INTO note VALUES (1, 2)"
)]
#[case::a_function_whose_answers_are_stored(
    "CREATE FUNCTION rate(n int) RETURNS int LANGUAGE sql IMMUTABLE RETURN n; CREATE FUNCTION rated(n int) RETURNS int LANGUAGE sql IMMUTABLE RETURN rate(n);
        CREATE TABLE note (n int CHECK (rated(n) > 0), m int GENERATED ALWAYS AS (rated(n)) STORED); CREATE UNIQUE INDEX by_rate ON note (rated(n))",
    &[("RETURN n;", "RETURN n * 10;")],
    "INSERT INTO note VALUES (1)",
    _,
    "(SELECT m = 10 FROM note) AND EXISTS (SELECT FROM note WHERE rated(n) = 10)"
)]
#[case::a_serial_that_becomes_an_identity(
    "CREATE TABLE note (id serial PRIMARY KEY)",
    &[("serial", "bigint GENERATED BY DEFAULT AS IDENTITY")],
    "INSERT INTO note SELECT FROM generate_series(1, 5)",
    &[(HazardKind::AlterColumnType, "public.note.id"), (HazardKind::DropSequence, "public.note_id_seq")],
    "nextval('note_id_seq') = 6"
)]
#[case::an_identity_that_becomes_a_serial(
    "CREATE TABLE note (id int GENERATED BY DEFAULT AS IDENTITY PRIMARY KEY)",
    &[("int GENERATED BY DEFAULT AS IDENTITY", "serial")],
    "INSERT INTO note SELECT FROM generate_series(1, 5)",
    &[(HazardKind::DropSequence, "public.note.id")],
    "nextval('note_id_seq') = 6"
)]
#[case::numbers_for_rows_that_have_some(
    "CREATE TABLE note (up int PRIMARY KEY, down int, year int)",
    &[
        ("up int", "up int GENERATED ALWAYS AS IDENTITY"),
        ("down int", "down int NOT NULL"),
        (
            "year int)",
            "year int); CREATE SEQUENCE unasked OWNED BY note.year; CREATE SEQUENCE falling AS int INCREMENT -1 OWNED BY note.down;
                ALTER TABLE note ALTER down SET DEFAULT nextval('falling')",
        ),
    ],
    "INSERT INTO note VALUES (7, -3, 2026)",
    _,
    "nextval('note_up_seq') = 8 AND nextval('falling') = -4 AND nextval('unasked') = 1"
)]
#[case::another_type_under_a_predicate_and_an_expression(
    "CREATE TABLE note (id int, size text); CREATE INDEX small ON note (id) WHERE size = '1'; CREATE INDEX lowered ON note (lower(size))",
    &[("size text", "size int"), ("'1'; CREATE INDEX lowered ON note (lower(size))", "1")],
    "INSERT INTO note VALUES (1, '1')",
    &[(HazardKind::AlterColumnType, "public.note.size")]
)]
#[case::another_type_under_columns_that_postgresql_computes(
    "CREATE TABLE note (n int, twice int GENERATED ALWAYS AS (n * 2) STORED NOT NULL, half int GENERATED ALWAYS AS (n / 2)); CREATE INDEX by_twice ON note (twice);
        CREATE VIEW page AS SELECT twice, half FROM note; COMMENT ON COLUMN note.twice IS 'kept'",
    &[("(n int", "(n bigint")],
    "INSERT INTO note VALUES (4)",
    &[(HazardKind::AlterColumnType, "public.note.n")],
    "(SELECT twice = 8 AND half = 2 FROM note)"
)]
#[case::keys_that_gain_a_column(
    "CREATE TABLE note (id int PRIMARY KEY, tenant int NOT NULL, code int, CONSTRAINT coded UNIQUE (code));
        COMMENT ON INDEX note_pkey IS 'its index'; COMMENT ON CONSTRAINT note_pkey ON note IS 'itself'",
    &[("id int PRIMARY KEY", "id int"), ("code int,", "code int, PRIMARY KEY (tenant, id),"), ("(code)", "(code, tenant)"), ("'itself'", "'the constraint'")],
    "INSERT INTO note VALUES (1, 1, 1)"
)]
#[case::a_materialized_view_that_the_application_fills(
    "CREATE TABLE sale (n int); CREATE MATERIALIZED VIEW kept AS SELECT n FROM sale WITH NO DATA; CREATE MATERIALIZED VIEW changed AS SELECT n FROM sale WITH NO DATA",
    &[("changed AS SELECT n", "changed AS SELECT n + 1 AS n")],
    "INSERT INTO sale VALUES (1); REFRESH MATERIALIZED VIEW kept; REFRESH MATERIALIZED VIEW changed",
    _,
    "(SELECT n FROM kept) = 1 AND (SELECT n FROM changed) = 2"
)]
#[case::rights_on_what_is_made_again(
    "CREATE TABLE note (n int, k int, half int GENERATED ALWAYS AS (k / 2)); CREATE VIEW page AS SELECT n, k, 1 AS gone FROM note; CREATE FUNCTION rated() RETURNS int RETURN 1;
        GRANT SELECT ON page TO pg_monitor; GRANT UPDATE (n, gone) ON page TO pg_monitor; GRANT SELECT (half) ON note TO pg_monitor; REVOKE EXECUTE ON FUNCTION rated FROM PUBLIC;
        GRANT EXECUTE ON FUNCTION rated TO pg_monitor",
    &[("(k / 2)", "(k / 2) STORED"), (", 1 AS gone", ""), ("(n, gone)", "(n)"), ("RETURNS int", "RETURNS bigint")],
    "INSERT INTO note VALUES (1, 2)"
)]
#[tokio::test]
async fn a_change_names_its_losses_and_ends_as_the_second_schema_alone(
    #[case] first: &str,
    #[case] edits: &[(&str, &str)],
    #[case] rows: &str,
    #[case(default(&[]))] losses: &[(HazardKind, &str)],
    #[case(default("true"))] holds: &str,
) -> Result<(), Box<dyn Error>> {
    let live = holding(&SharedServer::of_this_run()?, &format!("{first}; {rows}")).await?;
    let changes = converge(&live, &edits.iter().fold(first.to_owned(), |sql, (former, next)| sql.replace(former, next))).await?;
    assert_eq!(changes.hazards, hazards(losses), "losses of {changes}");
    let held = live.execute(format!("SET LOCAL enable_seqscan = off; DO $$ BEGIN ASSERT {holds}; END $$")).await;
    Ok(held.map_err(|failure| format!("{failure} for {holds} after {changes}"))?)
}

#[tokio::test]
async fn small_changes_of_each_kind_end_as_declared() -> Result<(), Box<dyn Error>> {
    const TABLE: &str = "CREATE TABLE note (id int PRIMARY KEY, n int, s text); CREATE FUNCTION touch() RETURNS trigger LANGUAGE plpgsql AS 'BEGIN RETURN NEW; END'; ";
    const PARTITIONS: &str = "CREATE TABLE sale (id int NOT NULL, k int NOT NULL) PARTITION BY RANGE (k); CREATE TABLE few PARTITION OF sale FOR VALUES FROM (0) TO (10); ";
    const CHANGES: &[(&str, &str, &str)] = &[
        (
            TABLE,
            "CREATE TRIGGER g BEFORE UPDATE ON note FOR EACH ROW EXECUTE FUNCTION touch(); ALTER TABLE note ENABLE ALWAYS TRIGGER g",
            "CREATE TRIGGER g BEFORE INSERT OR UPDATE OF n ON note FOR EACH ROW EXECUTE FUNCTION touch()",
        ),
        (
            TABLE,
            "CREATE CONSTRAINT TRIGGER g AFTER UPDATE ON note FOR EACH ROW EXECUTE FUNCTION touch()",
            "CREATE CONSTRAINT TRIGGER g AFTER UPDATE ON note DEFERRABLE INITIALLY DEFERRED FOR EACH ROW EXECUTE FUNCTION touch()",
        ),
        (TABLE, "CREATE RULE r AS ON DELETE TO note DO INSTEAD NOTHING", "CREATE RULE r AS ON UPDATE TO note DO INSTEAD NOTHING"),
        (TABLE, "CREATE STATISTICS s ON n, id FROM note", "CREATE STATISTICS s ON n, id FROM note; ALTER STATISTICS s SET STATISTICS 500"),
        (TABLE, "CREATE VIEW page AS SELECT id, n FROM note; CREATE VIEW front AS SELECT id FROM page", "CREATE VIEW page AS SELECT id FROM note; CREATE VIEW front AS SELECT id FROM page"),
        (TABLE, "CREATE VIEW a AS SELECT id FROM note; CREATE VIEW b AS SELECT id FROM a", "CREATE VIEW b AS SELECT id FROM note; CREATE VIEW a AS SELECT id FROM b"),
        (TABLE, "CREATE VIEW page AS SELECT n FROM note; ALTER VIEW page ALTER n SET DEFAULT 5", "CREATE VIEW page AS SELECT n AS m FROM note"),
        (TABLE, "CREATE INDEX i ON note (n); ALTER TABLE note CLUSTER ON i", "CREATE INDEX i ON note (s text_pattern_ops DESC) INCLUDE (n) WITH (fillfactor = 60); ALTER TABLE note CLUSTER ON i"),
        (TABLE, "ALTER TABLE note ADD CONSTRAINT u UNIQUE (n)", "CREATE UNIQUE INDEX u ON note (n)"),
        (TABLE, "CREATE UNIQUE INDEX u ON note (n)", "ALTER TABLE note ADD CONSTRAINT u UNIQUE (n)"),
        (TABLE, "CREATE TABLE line (n int CONSTRAINT f REFERENCES note)", "CREATE TABLE line (n int CONSTRAINT f REFERENCES note ON DELETE CASCADE DEFERRABLE)"),
        (TABLE, "", "ALTER TABLE note ADD b int REFERENCES note, ADD EXCLUDE USING gist (int4range(id, n) WITH &&), REPLICA IDENTITY FULL, SET UNLOGGED"),
        (PARTITIONS, "CREATE INDEX i ON sale (id)", "ALTER TABLE sale ADD PRIMARY KEY (id, k); CREATE INDEX j ON few (id)"),
        (PARTITIONS, "ALTER TABLE sale ADD m int GENERATED ALWAYS AS (id) STORED", "ALTER TABLE sale ADD m int GENERATED ALWAYS AS (id + 1) STORED"),
        (PARTITIONS, "", "CREATE TABLE place (id int PRIMARY KEY); ALTER TABLE sale ADD place int REFERENCES place"),
        (
            "CREATE TABLE trip (n bigint NOT NULL) PARTITION BY RANGE (n); CREATE TABLE part (n bigint NOT NULL) PARTITION BY HASH (n); ",
            "",
            "CREATE TABLE trip_rest PARTITION OF trip DEFAULT; CREATE TABLE part_0 PARTITION OF part FOR VALUES WITH (MODULUS 2, REMAINDER 0)",
        ),
        (
            "",
            "CREATE FUNCTION f(a int, b int) RETURNS int IMMUTABLE RETURN a; CREATE TABLE t (n int); CREATE INDEX i ON t (f(n, 1))",
            "CREATE FUNCTION f(a int, b int DEFAULT 2) RETURNS int IMMUTABLE RETURN a; CREATE TABLE t (n int); CREATE INDEX i ON t (f(n, 1))",
        ),
        ("", "CREATE FUNCTION f(a int, b int DEFAULT 2) RETURNS int RETURN a; CREATE VIEW v AS SELECT f(1)", "CREATE FUNCTION f(a int, b int) RETURNS int RETURN a; CREATE VIEW v AS SELECT f(1, 2)"),
        ("", "CREATE FUNCTION f(int) RETURNS int RETURN 1", "CREATE PROCEDURE f(int) LANGUAGE sql BEGIN ATOMIC SELECT 1; END"),
        ("", "CREATE FUNCTION f(int) RETURNS int RETURN 1; CREATE TABLE t (a int DEFAULT f(1))", "CREATE FUNCTION f(int) RETURNS bigint RETURN 1; CREATE TABLE t (a int DEFAULT f(1))"),
        (
            "CREATE FUNCTION f(int, int) RETURNS int IMMUTABLE RETURN $1 + $2; ",
            "CREATE AGGREGATE g(int) (SFUNC = f, STYPE = int); CREATE VIEW v AS SELECT g(1)",
            "CREATE AGGREGATE g(int) (SFUNC = f, STYPE = int, INITCOND = '1'); CREATE VIEW v AS SELECT g(1)",
        ),
        ("", "CREATE TYPE m AS ENUM ('a'); CREATE TABLE t (x m DEFAULT 'a')", "CREATE TYPE m AS ENUM ('a', 'b'); CREATE TABLE t (x m DEFAULT 'b'); CREATE INDEX i ON t (x) WHERE x = 'b'"),
        ("", "CREATE DOMAIN d AS int DEFAULT 1 CONSTRAINT c CHECK (value > 0); CREATE TABLE t (x d)", "CREATE DOMAIN d AS int DEFAULT 2 NOT NULL CONSTRAINT c CHECK (value > 1); CREATE TABLE t (x d)"),
        ("", "CREATE TABLE t (a int, b int GENERATED ALWAYS AS (a) STORED)", "CREATE TABLE t (a bigint, b int GENERATED ALWAYS AS (a))"),
        (
            "",
            "CREATE TABLE a (x int); CREATE TABLE b (y int)",
            "CREATE TABLE a (x int, b int); CREATE TABLE b (y int, a int UNIQUE); ALTER TABLE a ADD UNIQUE (b), ADD FOREIGN KEY (b) REFERENCES b (a);
                ALTER TABLE b ADD FOREIGN KEY (a) REFERENCES a (b)",
        ),
        ("CREATE TABLE t (a int, b int); ", "CREATE SEQUENCE s AS int OWNED BY t.a", "CREATE SEQUENCE s INCREMENT 5 OWNED BY t.b"),
        ("", "CREATE TABLE p (a int); CREATE TABLE c (b int) INHERITS (p)", "CREATE TABLE p (a int CHECK (a > 0), z int NOT NULL DEFAULT 1); CREATE TABLE c (b int) INHERITS (p)"),
    ];
    let server = SharedServer::of_this_run()?;
    let settling = stream::iter(CHANGES).map(async |&(shared, first, second)| converge(&holding(&server, &format!("{shared}{first}")).await?, &format!("{shared}{second}")).await);
    settling.buffer_unordered(8).collect::<Vec<_>>().await.into_iter().try_for_each(|settled| settled.map(drop))
}

#[tokio::test]
async fn an_index_outlives_a_new_name_and_a_key_outlives_the_columns_beside_it() -> Result<(), Box<dyn Error>> {
    const FILES: &str = "SELECT string_agg(pg_relation_filenode(indexrelid)::text, ' ' ORDER BY indexrelid) FROM pg_index WHERE indrelid = 'orders'::regclass";
    let first = "CREATE TABLE orders (id int PRIMARY KEY, total int, code int, fax text NOT NULL); CREATE INDEX a ON orders (total); CREATE INDEX b ON orders (code)";
    let live = holding(&SharedServer::of_this_run()?, first).await?;
    let before = live.value::<String>(FILES).await?;
    converge(&live, "CREATE TABLE orders (id int PRIMARY KEY, total int, code int); CREATE INDEX b ON orders (total); CREATE INDEX c ON orders (code)").await?;
    assert_eq!(live.value::<String>(FILES).await?, before, "the files of the three indexes");
    Ok(())
}

// --- [LOCKS]

#[tokio::test]
async fn tables_without_a_relation_change_in_transactions_of_their_own() -> Result<(), Box<dyn Error>> {
    const FIRST: &str = "CREATE TABLE orders (id int PRIMARY KEY); CREATE TABLE reading (id int); CREATE TABLE line (n int)";
    let live = holding(&SharedServer::of_this_run()?, FIRST).await?;
    let changes =
        converge(&live, "CREATE TABLE orders (id bigint PRIMARY KEY); CREATE TABLE reading (id int, drawn float DEFAULT random()); CREATE TABLE line (n int, o bigint REFERENCES orders)").await?;
    let named = |step: &Step| ["orders", "reading", "line"].into_iter().filter(|table| step.statements.iter().any(|statement| statement.contains(&format!("TABLE public.{table} ")))).collect_vec();
    let transactions = changes.steps.iter().filter(|step| matches!(step.mode, Mode::Transaction(_))).map(named).collect::<BTreeSet<_>>();
    assert_eq!(transactions, [vec!["orders", "line"], vec!["reading"]].into(), "tables that wait for one another in {changes}");
    Ok(())
}

#[tokio::test]
async fn a_constraint_that_locks_the_tables_of_a_domain_while_it_reads_them_waits_no_longer_than_a_transaction() -> Result<(), Box<dyn Error>> {
    let live = holding(&SharedServer::of_this_run()?, "CREATE DOMAIN size AS int; CREATE TABLE note (n size)").await?;
    let declared = live.describe("ALTER DOMAIN size ADD CONSTRAINT positive CHECK (value > 0)").await?;
    let changes = live.catalog().await?.changes(&declared, &Retention { .. })?;
    let modes = changes.steps.into_iter().map(|step| step.mode).collect_vec();
    assert_eq!(modes, [Mode::Transaction(Work::Definition), Mode::Transaction(Work::Scan)], "how the constraint is added and how the rows are judged");
    Ok(())
}

// --- [EXPOSURE]

#[tokio::test]
async fn rows_that_a_change_shows_to_more_readers_are_named_by_the_object_that_shows_them() -> Result<(), Box<dyn Error>> {
    const OPEN: &str =
        "CREATE TABLE note (id int, owner name); CREATE TABLE tag (id int); CREATE FUNCTION mine() RETURNS int STABLE RETURN 1; CREATE FUNCTION own() RETURNS int STABLE RETURN mine(); ";
    const GUARDED: &str = "ALTER TABLE note ENABLE ROW LEVEL SECURITY; CREATE POLICY p ON note USING (id = own()); ";
    const FEWER: &str = "CREATE POLICY q ON note AS RESTRICTIVE USING (id > 0); ";
    const PAGE: &str = "CREATE VIEW page AS SELECT id FROM note; ";
    let (guarded, policy) = (|more: &str| format!("{GUARDED}{more}"), |policy: &str| GUARDED.replace("note USING (id = own())", policy));
    let count = |body: &str| format!("CREATE FUNCTION counted() RETURNS bigint LANGUAGE sql SECURITY DEFINER {body}; ");
    let [text, atomic, other] = ["AS 'SELECT count(*) FROM note'", "RETURN (SELECT count(*) FROM note)", "RETURN (SELECT count(*) FROM tag)"].map(count);
    let changes: [(String, String, &[&str]); 26] = [
        (guarded(""), String::new(), &["note"]),
        (guarded(""), policy("note USING (id = 2)"), &["note.p"]),
        (guarded(""), policy("note TO pg_monitor USING (id = own())"), &["note.p"]),
        (guarded(""), policy("note AS RESTRICTIVE USING (id = own())"), &[]),
        (guarded(""), guarded("CREATE POLICY q ON note FOR UPDATE USING (true)"), &["note.q"]),
        (guarded(""), guarded("CREATE POLICY q ON note FOR INSERT WITH CHECK (true)"), &[]),
        (guarded(&format!("{FEWER}ALTER TABLE note FORCE ROW LEVEL SECURITY")), guarded(""), &["note", "note.q"]),
        (guarded(FEWER), guarded(&FEWER.replace("id > 0", "id > 1")), &["note.q"]),
        (guarded(FEWER), guarded(&FEWER.replace("AS RESTRICTIVE ", "")), &["note.q"]),
        (guarded(""), guarded(FEWER), &[]),
        (guarded(""), "ALTER TABLE note ENABLE ROW LEVEL SECURITY".to_owned(), &[]),
        (String::new(), guarded(""), &[]),
        (guarded(""), guarded("CREATE OR REPLACE FUNCTION mine() RETURNS int STABLE RETURN 2"), &["note.p"]),
        (guarded(""), guarded(PAGE), &["page"]),
        (guarded(""), guarded(&PAGE.replace("VIEW", "MATERIALIZED VIEW")), &["page"]),
        (guarded(""), guarded("CREATE VIEW page WITH (security_invoker) AS SELECT id FROM note; CREATE VIEW front AS SELECT id FROM page"), &[]),
        (guarded(PAGE), guarded(&format!("{PAGE}CREATE VIEW front AS SELECT id FROM page")), &["front"]),
        (PAGE.to_owned(), guarded(PAGE), &["page"]),
        (PAGE.replace("page", "page WITH (security_invoker)"), PAGE.to_owned(), &["page"]),
        (PAGE.replace("page", "page WITH (security_barrier)"), PAGE.to_owned(), &["page"]),
        (guarded(""), guarded(&text), &["counted()"]),
        (guarded(""), guarded(&atomic), &["counted()"]),
        (guarded(""), guarded(&other), &[]),
        (String::new(), text.clone(), &[]),
        (text.clone(), guarded(&text), &["counted()"]),
        (guarded(&text), guarded(&format!("{text}CREATE TABLE line (n int)")), &[]),
    ];
    let database = holding(&SharedServer::of_this_run()?, OPEN).await?;
    let exposing = |paths: &[&str]| paths.iter().map(|path| Hazard { kind: HazardKind::ExposeRows, path: format!("public.{path}") }).collect::<BTreeSet<_>>();
    for (first, second, exposed) in changes {
        let [live, declared] = [database.describe(first.as_str()).await?, database.describe(second.as_str()).await?];
        assert_eq!(live.changes(&declared, &Retention { .. })?.hazards, exposing(exposed), "rows shown by {second}, after {first}");
    }
    let declared = database.describe(GUARDED).await?;
    for (view, exposed) in [(PAGE.to_owned(), ["page"].as_slice()), (PAGE.replace("page", "page WITH (security_invoker)"), &[])] {
        let live = database.describe(view.as_str()).await?;
        let versions = BTreeMap::from([("former".to_owned(), live.interface())]);
        assert_eq!(live.changes(&declared, &Retention { versions: &versions, .. })?.hazards, exposing(exposed), "rows shown by {view}, which a former version alone reads");
    }
    Ok(())
}

// --- [VERSIONS]

#[tokio::test]
async fn a_version_in_service_keeps_what_it_names_while_the_next_one_writes_and_leaves_nothing_behind() -> Result<(), Box<dyn Error>> {
    const FORMER: &str = "CREATE TYPE mood AS ENUM ('good'); CREATE FUNCTION touch() RETURNS trigger LANGUAGE plpgsql AS 'BEGIN RETURN NEW; END';
        CREATE TABLE orders (id int PRIMARY KEY, total int, fax text NOT NULL CHECK (length(fax) < 9), UNIQUE (total, fax)); CREATE INDEX by_fax ON orders (fax);
        CREATE TABLE note (id serial, feeling mood); CREATE TRIGGER touched BEFORE INSERT ON note FOR EACH ROW EXECUTE FUNCTION touch(); CREATE VIEW page AS SELECT id, fax FROM orders";
    const NEXT: &str = "CREATE TABLE orders (id int PRIMARY KEY, total int, remark text)";
    let server = SharedServer::of_this_run()?;
    let (live, blank) = both(holding(&server, FORMER), server.database("blank")).await?;
    let former = live.catalog().await?;
    let versions = BTreeMap::from([("former".to_owned(), former.interface())]);
    let losses = hazards(&[(HazardKind::DropColumn, "public.orders.fax"), (HazardKind::DropTable, "public.note"), (HazardKind::DropType, "public.mood")]);
    let changes = former.changes(&blank.describe(NEXT).await?, &Retention { versions: &versions, .. })?;
    let relaxed = changes.dispositions.iter().filter(|(_, disposition)| **disposition == Disposition::Relaxed).map(|(id, _)| id.path.as_str()).collect_vec();
    assert_eq!(
        (&changes.hazards, relaxed),
        (&losses, vec!["public.orders.orders_fax_check", "public.orders.orders_fax_not_null"]),
        "losses that wait, and what would refuse a row of the next version"
    );
    assert!(changes.dispositions.values().all(|disposition| *disposition != Disposition::Dropped), "{:?}", changes.dispositions);
    live.run(&changes.steps, Limits { .. }).await?;
    live.execute("INSERT INTO orders (id, total, remark) VALUES (1, 5, 'next'), (2, 5, 'next')").await?;
    live.execute("INSERT INTO orders (id, total, fax) VALUES (3, 5, '0911'); INSERT INTO note (feeling) VALUES ('good')").await?;
    assert_eq!(live.value::<String>("SELECT string_agg(concat_ws(' ', id, fax), ', ' ORDER BY id) FROM page").await?, "1, 2, 3 0911", "rows of both versions in the view of the former one");
    assert_eq!(converge(&live, NEXT).await?.hazards, losses, "losses once nobody names them");
    Ok(())
}

#[tokio::test]
async fn a_declared_schema_that_could_not_live_with_what_stays_is_refused_with_the_object_at_fault() -> Result<(), Box<dyn Error>> {
    const HELD: &str = "CREATE TYPE mood AS ENUM ('good', 'bad'); CREATE TABLE note (feeling mood); CREATE FUNCTION near(int, int) RETURNS bool IMMUTABLE RETURN true;
        CREATE FUNCTION place(int) RETURNS int IMMUTABLE RETURN $1 % 4; CREATE TABLE seat (n int) PARTITION BY LIST (place(n))";
    const REFUSED: [(&str, &str, &str); 7] = [
        ("DROP TABLE note; CREATE VIEW note AS SELECT 1 AS id", "", "table public.note"),
        ("ALTER TABLE note ALTER feeling TYPE text; DROP TYPE mood; CREATE TYPE mood AS ENUM ('good'); ALTER TABLE note ALTER feeling TYPE mood USING feeling::mood", "", "type public.mood"),
        ("CREATE COLLATION sorted (locale = 'C')", "", "collation public.sorted"),
        ("", "ALTER TABLE note ADD COLUMN hand int NOT NULL", "column public.note.hand"),
        ("ALTER TABLE note ALTER feeling TYPE text", "CREATE PUBLICATION feed FOR TABLE note (feeling)", "column public.note.feeling"),
        (
            "DROP FUNCTION near; CREATE FUNCTION near(int, int) RETURNS int IMMUTABLE RETURN 1",
            "CREATE OPERATOR === (LEFTARG = int, RIGHTARG = int, FUNCTION = near)",
            "routine public.near(integer,integer)",
        ),
        ("CREATE OR REPLACE FUNCTION place(int) RETURNS int IMMUTABLE RETURN $1 % 5", "", "routine public.place(integer)"),
    ];
    let database = holding(&SharedServer::of_this_run()?, HELD).await?;
    let versions = BTreeMap::from([("former".to_owned(), database.catalog().await?.interface())]);
    let excluded = BTreeSet::from([id(Kind::Column, "public.note.hand"), id(Kind::Constraint, "public.note.note_hand_not_null")]);
    for (declaration, by_hand, fault) in REFUSED {
        let (declared, live) = (database.describe(declaration).await?, database.describe(by_hand).await?);
        let conflict = live.changes(&declared, &Retention { versions: &versions, excluded: &excluded, .. }).err().ok_or(declaration)?;
        let named = match &conflict {
            Conflict::Dependent { object, .. } | Conflict::Occupied { object, .. } => object.to_string(),
            Conflict::Unsupported(objects) => objects.first().clone(),
            Conflict::Obstructed(obstacles) => obstacles.first().object.to_string(),
            Conflict::Reserved(_) | Conflict::Cycle(_) => String::new(),
        };
        assert_eq!(named, fault, "the object at fault for {declaration}, as {conflict}");
    }
    Ok(())
}

#[tokio::test]
async fn a_version_learns_what_a_later_schema_takes_from_it_refuses_it_or_adds_to_what_it_reads() -> Result<(), Box<dyn Error>> {
    const FORMER: &str = "
        CREATE TYPE mood AS ENUM ('good'); CREATE FUNCTION touch() RETURNS trigger LANGUAGE plpgsql AS 'BEGIN RETURN NEW; END';
        CREATE FUNCTION total(int, int DEFAULT 1) RETURNS int LANGUAGE sql AS 'SELECT 1';
        CREATE TABLE orders (id bigint GENERATED BY DEFAULT AS IDENTITY PRIMARY KEY, note text NOT NULL DEFAULT 'x', amount int, feeling mood, mail text CONSTRAINT mails UNIQUE,
            place int CONSTRAINT places UNIQUE DEFERRABLE);
        CREATE TABLE line (n bigint CONSTRAINT ordered REFERENCES orders ON DELETE CASCADE, s serial);
        ALTER TABLE orders ENABLE ROW LEVEL SECURITY; CREATE POLICY own ON orders USING (id > 0)";
    const FITTING: [&str; 12] = [
        "ALTER TABLE orders ADD extra int NOT NULL DEFAULT 1 CHECK (extra > 0), ADD code text UNIQUE; CREATE TABLE tag (id int)",
        "ALTER TABLE orders ADD extra int, ADD UNIQUE (amount, extra)",
        "ALTER TABLE orders ADD UNIQUE (id, amount)",
        "ALTER TABLE orders ADD CONSTRAINT lowest CHECK (amount > 0) NOT ENFORCED",
        "CREATE TRIGGER touched BEFORE UPDATE ON orders FOR EACH ROW EXECUTE FUNCTION touch(); ALTER TABLE orders DISABLE TRIGGER touched",
        "CREATE POLICY shared ON orders USING (amount = 1)",
        "ALTER TABLE orders RENAME TO bill; CREATE VIEW orders WITH (security_invoker) AS SELECT id, note, amount, feeling, mail, place FROM bill",
        "CREATE TABLE tag (o bigint REFERENCES orders ON DELETE CASCADE ON UPDATE CASCADE)",
        "CREATE UNIQUE INDEX one ON orders (mail, amount)",
        "CREATE UNIQUE INDEX one ON orders (mail) WHERE amount = 1",
        "ALTER TABLE orders DROP CONSTRAINT mails; CREATE UNIQUE INDEX one ON orders (mail)",
        "ALTER TABLE line DROP CONSTRAINT ordered, ADD CONSTRAINT ordered FOREIGN KEY (n) REFERENCES orders ON DELETE SET NULL",
    ];
    const WIDENING: [(&str, Kind, &str); 5] = [
        ("ALTER TABLE orders ALTER note DROP NOT NULL", Kind::Column, "public.orders.note"),
        ("ALTER TYPE mood ADD VALUE 'fine'", Kind::Type, "public.mood"),
        ("CREATE TABLE tag (o bigint CONSTRAINT kept REFERENCES orders)", Kind::Constraint, "public.tag.kept"),
        ("ALTER TABLE orders DROP CONSTRAINT mails", Kind::Constraint, "public.orders.mails"),
        ("ALTER TABLE line DROP CONSTRAINT ordered", Kind::Constraint, "public.line.ordered"),
    ];
    const RESTRICTING: [(&str, Kind, &str); 16] = [
        ("ALTER TABLE orders ADD extra int NOT NULL", Kind::Column, "public.orders.extra"),
        ("ALTER TABLE orders ALTER amount SET NOT NULL", Kind::Column, "public.orders.amount"),
        ("CREATE DOMAIN given AS text NOT NULL; CREATE DOMAIN said AS given; ALTER TABLE orders ADD extra said", Kind::Column, "public.orders.extra"),
        ("ALTER TABLE orders ADD CONSTRAINT lowest CHECK (amount > 0) NOT VALID", Kind::Constraint, "public.orders.lowest"),
        ("ALTER TABLE orders ADD extra int, ADD CONSTRAINT one UNIQUE NULLS NOT DISTINCT (amount, extra)", Kind::Constraint, "public.orders.one"),
        ("ALTER TABLE orders ADD extra int, ADD CONSTRAINT one UNIQUE (amount) INCLUDE (extra)", Kind::Constraint, "public.orders.one"),
        ("ALTER TABLE orders ADD CONSTRAINT one EXCLUDE USING gist (int4range(place, amount) WITH &&)", Kind::Constraint, "public.orders.one"),
        ("ALTER TABLE orders DROP CONSTRAINT places, ADD CONSTRAINT places UNIQUE (place)", Kind::Constraint, "public.orders.places"),
        ("ALTER TABLE line DROP CONSTRAINT ordered, ADD CONSTRAINT ordered FOREIGN KEY (n) REFERENCES orders", Kind::Constraint, "public.line.ordered"),
        ("CREATE UNIQUE INDEX one ON orders (amount) WHERE note = 'x'", Kind::Index, "public.one"),
        ("CREATE UNIQUE INDEX one ON orders (lower(mail))", Kind::Index, "public.one"),
        ("CREATE TRIGGER touched BEFORE UPDATE ON orders FOR EACH ROW EXECUTE FUNCTION touch()", Kind::Trigger, "public.orders.touched"),
        ("CREATE POLICY few ON orders AS RESTRICTIVE USING (amount = 1)", Kind::Policy, "public.orders.few"),
        ("DROP POLICY own ON orders", Kind::Policy, "public.orders.own"),
        ("ALTER TABLE line ENABLE ROW LEVEL SECURITY", Kind::RowSecurity, "public.line"),
        ("ALTER TABLE orders FORCE ROW LEVEL SECURITY", Kind::ForcedRowSecurity, "public.orders"),
    ];
    const CHANGING: [(&str, Kind, &str, [&str; 2]); 6] = [
        ("ALTER TABLE orders ALTER amount TYPE bigint", Kind::Column, "public.orders.amount", ["integer", "bigint"]),
        ("ALTER TABLE orders ALTER note DROP DEFAULT", Kind::Column, "public.orders.note", ["with a default", "without a default"]),
        ("ALTER TABLE orders ALTER id SET GENERATED ALWAYS", Kind::Column, "public.orders.id", ["an identity that takes values", "generated always"]),
        (
            "ALTER TABLE orders RENAME TO bill; CREATE VIEW orders WITH (security_invoker) AS SELECT id, note, amount + 0 AS amount, feeling, mail, place FROM bill",
            Kind::Column,
            "public.orders.amount",
            ["without a default", "generated always"],
        ),
        ("DROP FUNCTION total; CREATE FUNCTION total(int, int DEFAULT 1) RETURNS bigint LANGUAGE sql AS 'SELECT 1::bigint'", Kind::Routine, "public.total(integer,integer)", [
            "(integer, integer) RETURNS integer",
            "(integer, integer) RETURNS bigint",
        ]),
        ("DROP FUNCTION total; CREATE FUNCTION total(int, int) RETURNS int LANGUAGE sql AS 'SELECT 1'", Kind::Routine, "public.total(integer,integer)", ["with 1 defaults", "with 0 defaults"]),
    ];
    let obstacle = |kind, path, reason| Obstacle { object: id(kind, path), reason };
    let (fits, refuses) = (|widened| Compatibility::Compatible { widened }, |kind, path, reason| Compatibility::Incompatible(nev![obstacle(kind, path, reason)]));
    let answers = chain!(
        FITTING.map(|change| (change, fits(Vec::new()))),
        WIDENING.map(|(change, kind, path)| (change, fits(vec![obstacle(kind, path, Reason::Widens)]))),
        [("ALTER SEQUENCE line_s_seq RENAME TO counted", fits(vec![obstacle(Kind::Sequence, "public.line_s_seq", Reason::Missing)]))],
        [("ALTER TABLE orders DROP note", refuses(Kind::Column, "public.orders.note", Reason::Missing))],
        RESTRICTING.map(|(change, kind, path)| (change, refuses(kind, path, Reason::Restricts))),
        CHANGING.map(|(change, kind, path, [from, to])| (change, refuses(kind, path, Reason::Changed { from: from.to_owned(), to: to.to_owned() }))),
    );
    let database = holding(&SharedServer::of_this_run()?, FORMER).await?;
    let former = database.catalog().await?.interface();
    for (change, expected) in answers {
        assert_eq!(former.compatibility(&database.describe(change).await?.interface(), &BTreeSet::new()), expected, "the former version after {change}");
    }
    Ok(())
}

// --- [PARTITIONS]

#[tokio::test]
async fn partitions_that_somebody_else_makes_and_retires_are_no_part_of_a_change() -> Result<(), Box<dyn Error>> {
    const PARENTS: &str = r#"CREATE TABLE "Events" (at date) PARTITION BY RANGE (at); CREATE TABLE own (at date) PARTITION BY RANGE (at)"#;
    const PARTITIONS: &str = r#"
        CREATE TABLE june PARTITION OF "Events" FOR VALUES FROM ('2026-06-01') TO ('2026-07-01'); CREATE TABLE may PARTITION OF "Events" FOR VALUES FROM ('2026-05-01') TO ('2026-06-01');
        CREATE TABLE own_may PARTITION OF own FOR VALUES FROM ('2026-05-01') TO ('2026-06-01'); COMMENT ON TABLE may IS '{"retired_from": {"schema": "public", "name": "Events"}}';
        ALTER TABLE "Events" DETACH PARTITION may"#;
    let (database, scope) = (holding(&SharedServer::of_this_run()?, PARENTS).await?, Scope { partitioned: &[r#"public."Events""#], .. });
    let read = async || Catalog::read(&mut *database.pool.acquire().await?, &scope).await;
    let declared = read().await?;
    database.execute(PARTITIONS).await?;
    let changes = read().await?.changes(&declared, &Retention { .. })?;
    assert_eq!(changes.hazards, hazards(&[(HazardKind::DropTable, "public.own_may")]), "tables that leave, of a partition in place, a detached one and one the schema itself owns");
    Ok(())
}
