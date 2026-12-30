use core::error::Error;
use std::collections::{BTreeMap, BTreeSet};

use futures::stream::{self, StreamExt};
use rstest::rstest;
use sqlx::{AssertSqlSafe, ConnectOptions, Connection, PgPool};
use zirbana_postgres::hazards::{Hazard, HazardKind};
use zirbana_postgres::schema::catalog::{Catalog, Compatibility, Id, Kind, Reason, Scope, Work};
use zirbana_postgres::schema::changes::{Changes, Conflict, Disposition, Retention, Step};
use zirbana_postgres_tests::{SharedServer, both};

// --- [FIXTURES] ------------------------------------------------------------------------

const SCHEMAS: &str = "public|shop";

const FILES: &str = "SELECT coalesce(string_agg(pg_relation_filenode(indexrelid)::text, ' ' ORDER BY indexrelid), '') FROM pg_index WHERE indrelid = 'orders'::regclass";

#[derive(Clone, Copy)]
struct Change {
    first: &'static str,
    second: &'static str,
    rows: &'static str,
    losses: &'static [(HazardKind, &'static str)] = &[],
    holds: &'static str = "true",
}

async fn database(server: &SharedServer, purpose: &str, sql: &str) -> Result<PgPool, Box<dyn Error>> {
    let pool = server.pool(purpose).await?;
    sqlx::raw_sql(AssertSqlSafe(sql)).execute(&pool).await?;
    Ok(pool)
}

async fn catalog(pool: &PgPool) -> Result<Catalog, sqlx::Error> { Catalog::read(&mut *pool.acquire().await?, &Scope { .. }).await }

async fn described(pool: &PgPool, sql: &str) -> Result<Catalog, sqlx::Error> {
    let mut transaction = pool.begin().await?;
    sqlx::raw_sql(AssertSqlSafe(sql)).execute(&mut *transaction).await?;
    let described = Catalog::read(&mut transaction, &Scope { .. }).await?;
    transaction.rollback().await.map(|()| described)
}

async fn definition(server: &SharedServer, pool: &PgPool) -> Result<BTreeSet<String>, Box<dyn Error>> { server.definition(pool.connect_options().get_database().unwrap_or_default(), SCHEMAS).await }

async fn text(pool: &PgPool, query: &'static str) -> Result<String, sqlx::Error> { sqlx::query_scalar(query).fetch_one(pool).await }

async fn run(pool: &PgPool, step: &Step) -> Result<(), Box<dyn Error>> {
    let options = (*pool.connect_options()).clone().options([("check_function_bodies", "off"), ("search_path", "")]);
    let mut connection = options.connect().await?;
    let statements = step.statements().map(|statement| AssertSqlSafe(statement.clone()));
    match step {
        Step::Transaction { .. } | Step::Build { .. } => {
            let mut transaction = connection.begin().await?;
            for statement in statements {
                sqlx::raw_sql(statement).execute(&mut *transaction).await.map_err(|error| format!("{step}: {error}"))?;
            }
            transaction.commit().await?;
        }
        Step::Alone { .. } | Step::IndexRemoval { .. } | Step::ConcurrentIndex { .. } | Step::Backfill { .. } =>
            for statement in statements {
                sqlx::raw_sql(statement).execute(&mut connection).await.map_err(|error| format!("{step}: {error}"))?;
            },
    }
    Ok(connection.close().await?)
}

async fn apply(pool: &PgPool, changes: &Changes) -> Result<(), Box<dyn Error>> {
    for step in &changes.steps {
        run(pool, step).await?;
    }
    Ok(())
}

async fn settle(server: &SharedServer, Change { first, second, rows, losses, holds }: Change) -> Result<(), Box<dyn Error>> {
    let (live, alone) = both(database(server, "changed", first), database(server, "alone", second)).await?;
    sqlx::raw_sql(rows).execute(&live).await?;
    let declared = catalog(&alone).await?;
    let reviewed = catalog(&live).await?.changes(&declared, &Retention { .. })?;
    assert_eq!(reviewed.hazards, hazards(losses), "losses of {reviewed}");
    for (done, step) in (1..).zip(&reviewed.steps) {
        run(&live, step).await?;
        let left = catalog(&live).await?.remaining_changes(&declared, &Retention { .. }, &reviewed)?;
        assert_eq!(left.as_ref().map(|left| left.steps.as_slice()), reviewed.steps.get(done..), "what is left after {step}");
    }
    let (held, wanted) = both(definition(server, &live), definition(server, &alone)).await?;
    assert_eq!(held, wanted, "what pg_dump reads after {reviewed}, or of the second schema alone");
    let mut reading = live.begin().await?;
    sqlx::raw_sql("SET LOCAL enable_seqscan = off").execute(&mut *reading).await?;
    assert!(sqlx::query_scalar::<_, bool>(AssertSqlSafe(format!("SELECT {holds}"))).fetch_one(&mut *reading).await?, "{holds} after {reviewed}");
    reading.rollback().await?;
    both(server.drop_database(&live), server.drop_database(&alone)).await?;
    Ok(())
}

fn hazards(named: &[(HazardKind, &str)]) -> BTreeSet<Hazard> { named.iter().map(|&(kind, path)| Hazard { kind, path: path.to_owned() }).collect() }

fn id(kind: Kind, path: &str) -> Id { Id { kind, path: path.to_owned() } }

// --- [TESTS] ---------------------------------------------------------------------------

#[rstest]
#[case::a_type_and_a_routine_that_a_view_reads(Change {
    first: "CREATE TYPE mood AS ENUM ('good', 'bad'); CREATE TABLE note (feeling mood); CREATE FUNCTION rated() RETURNS int RETURN 1; CREATE VIEW page AS SELECT feeling, rated() AS stars FROM note",
    second: "CREATE TYPE mood AS ENUM ('best', 'good', 'fine', 'bad'); CREATE TABLE note (feeling mood); CREATE FUNCTION rated() RETURNS bigint RETURN 2;
        CREATE VIEW page AS SELECT feeling, rated() AS stars FROM note",
    rows: "INSERT INTO note VALUES ('bad')",
    ..
})]
#[case::a_column_under_views_and_a_materialized_view(Change {
    first: "CREATE TABLE note (size int); CREATE INDEX by_size ON note (size); CREATE VIEW page AS SELECT size FROM note; CREATE VIEW front AS SELECT size FROM page;
        CREATE MATERIALIZED VIEW total AS SELECT sum(size) AS size FROM page; CREATE UNIQUE INDEX one ON total (size)",
    second: "CREATE TABLE note (size bigint); CREATE INDEX by_size ON note (size); CREATE VIEW page AS SELECT size FROM note; CREATE VIEW front AS SELECT size FROM page;
        CREATE MATERIALIZED VIEW total AS SELECT sum(size) AS size FROM page; CREATE UNIQUE INDEX one ON total (size)",
    rows: "INSERT INTO note VALUES (7)",
    losses: &[(HazardKind::AlterColumnType, "public.note.size")],
    ..
})]
#[case::a_materialized_view_that_others_read(Change {
    first: "CREATE TABLE sale (n int); CREATE MATERIALIZED VIEW daily AS SELECT n FROM sale; CREATE INDEX by_n ON daily (n); COMMENT ON MATERIALIZED VIEW daily IS 'sales';
        CREATE VIEW page AS SELECT n FROM daily; CREATE MATERIALIZED VIEW weekly AS SELECT n FROM daily",
    second: "CREATE TABLE sale (n int); CREATE MATERIALIZED VIEW daily WITH (fillfactor = 80) AS SELECT n FROM sale WHERE n > 0; CREATE INDEX by_n ON daily (n); CREATE INDEX down ON daily (n DESC);
        COMMENT ON MATERIALIZED VIEW daily IS 'sales'; CREATE VIEW page AS SELECT n FROM daily; CREATE MATERIALIZED VIEW weekly AS SELECT n FROM daily",
    rows: "INSERT INTO sale VALUES (1)",
    ..
})]
#[case::a_table_that_leaves_its_parent(Change {
    first: "CREATE TABLE asset (id int, note text NOT NULL, CHECK (id > 0)); CREATE TABLE photo (width int) INHERITS (asset); CREATE TABLE scan (dpi int) INHERITS (photo)",
    second: "CREATE TABLE asset (id int, note text NOT NULL, CHECK (id > 0)); CREATE TABLE photo (id int, width int); CREATE TABLE scan (dpi int) INHERITS (photo)",
    rows: "INSERT INTO photo VALUES (7, 'lost', 3)",
    losses: &[(HazardKind::DropColumn, "public.photo.note")],
    ..
})]
#[case::a_table_that_leaves_one_of_two_parents(Change {
    first: "CREATE TABLE asset (id int, note text); CREATE TABLE dated (id int, taken date); CREATE TABLE photo () INHERITS (asset, dated)",
    second: "CREATE TABLE asset (id int, note text); CREATE TABLE dated (id int, taken date); CREATE TABLE photo () INHERITS (dated)",
    rows: "INSERT INTO photo VALUES (7, 'lost', '2026-05-01')",
    losses: &[(HazardKind::DropColumn, "public.photo.note")],
    ..
})]
#[case::partitions_with_other_bounds_and_one_that_stands_alone(Change {
    first: "CREATE TABLE sale (id int, sold date) PARTITION BY RANGE (sold); CREATE INDEX by_id ON sale (id); CREATE TABLE former PARTITION OF sale FOR VALUES FROM ('2025-01-01') TO ('2026-01-01');
        CREATE TABLE year PARTITION OF sale FOR VALUES FROM ('2026-01-01') TO ('2027-01-01')",
    second: "CREATE TABLE sale (id int, sold date) PARTITION BY RANGE (sold); CREATE INDEX by_id ON sale (id); CREATE TABLE former (id int, sold date);
        CREATE TABLE year PARTITION OF sale FOR VALUES FROM ('2026-01-01') TO ('2026-07-01'); CREATE TABLE half PARTITION OF sale FOR VALUES FROM ('2026-07-01') TO ('2027-01-01')",
    rows: "INSERT INTO sale VALUES (7, '2025-05-01'), (8, '2026-05-01')",
    ..
})]
#[case::parts_with_other_names(Change {
    first: "CREATE FUNCTION touch() RETURNS trigger LANGUAGE plpgsql AS 'BEGIN RETURN NEW; END';
        CREATE TABLE note (id int CONSTRAINT key_1 PRIMARY KEY, size int CONSTRAINT set_1 NOT NULL CONSTRAINT one_1 UNIQUE, place serial, CONSTRAINT lowest_1 CHECK (size > 0));
        CREATE INDEX size_1 ON note (size); COMMENT ON INDEX size_1 IS 'kept'; CREATE STATISTICS both_1 ON id, size FROM note; CREATE POLICY own_1 ON note USING (size > 1);
        CREATE TRIGGER touched_1 BEFORE UPDATE ON note FOR EACH ROW EXECUTE FUNCTION touch();
        CREATE RULE quiet_1 AS ON DELETE TO note DO INSTEAD NOTHING; ALTER TABLE note REPLICA IDENTITY USING INDEX key_1",
    second: "CREATE FUNCTION touch() RETURNS trigger LANGUAGE plpgsql AS 'BEGIN RETURN NEW; END'; CREATE SEQUENCE place_2 AS int;
        CREATE TABLE note (id int CONSTRAINT key_2 PRIMARY KEY, size int CONSTRAINT set_2 NOT NULL CONSTRAINT one_2 UNIQUE, place int NOT NULL DEFAULT nextval('place_2'),
            CONSTRAINT lowest_2 CHECK (size > 0));
        ALTER SEQUENCE place_2 OWNED BY note.place;
        CREATE INDEX size_2 ON note (size); COMMENT ON INDEX size_2 IS 'kept'; CREATE STATISTICS both_2 ON id, size FROM note; CREATE POLICY own_2 ON note USING (size > 1);
        CREATE TRIGGER touched_2 BEFORE UPDATE ON note FOR EACH ROW EXECUTE FUNCTION touch();
        CREATE RULE quiet_2 AS ON DELETE TO note DO INSTEAD NOTHING; ALTER TABLE note REPLICA IDENTITY USING INDEX key_2",
    rows: "INSERT INTO note (id, size) VALUES (1, 2)",
    ..
})]
#[case::a_not_null_that_a_child_names_its_own_way(Change {
    first: "CREATE TABLE asset (id int CONSTRAINT set_1 NOT NULL); CREATE TABLE photo (id int CONSTRAINT own NOT NULL); ALTER TABLE photo INHERIT asset",
    second: "CREATE TABLE asset (id int CONSTRAINT set_2 NOT NULL); CREATE TABLE photo (id int CONSTRAINT own NOT NULL); ALTER TABLE photo INHERIT asset",
    rows: "INSERT INTO photo VALUES (1)",
    ..
})]
#[case::indexes_that_exchange_their_names(Change {
    first: "CREATE TABLE note (id int, size int); CREATE INDEX one ON note (id); CREATE INDEX two ON note (size)",
    second: "CREATE TABLE note (id int, size int); CREATE INDEX one ON note (size); CREATE INDEX two ON note (id)",
    rows: "INSERT INTO note VALUES (1, 2)",
    ..
})]
#[case::names_that_pass_to_objects_of_another_kind(Change {
    first: "CREATE TABLE note (id int); CREATE TABLE tag (id int UNIQUE); CREATE VIEW page AS SELECT 1 AS one",
    second: "CREATE VIEW note AS SELECT 1 AS id; CREATE TABLE tag (id int); CREATE INDEX tag_id_key ON tag (id); CREATE TABLE page (one int)",
    rows: "INSERT INTO tag VALUES (1)",
    losses: &[(HazardKind::DropTable, "public.note")],
    ..
})]
#[case::constraints_that_await_their_validation(Change {
    first: "CREATE TABLE note (id int, size int); ALTER TABLE note ADD CONSTRAINT given NOT NULL id NOT VALID, ADD CONSTRAINT lowest CHECK (size > 0) NOT VALID",
    second: "CREATE TABLE note (id int CONSTRAINT given NOT NULL, size int CONSTRAINT lowest CHECK (size > 0))",
    rows: "INSERT INTO note VALUES (1, 2)",
    ..
})]
#[case::a_function_whose_answers_are_stored(Change {
    first: "CREATE FUNCTION rate(n int) RETURNS int LANGUAGE sql IMMUTABLE RETURN n; CREATE FUNCTION rated(n int) RETURNS int LANGUAGE sql IMMUTABLE RETURN rate(n);
        CREATE TABLE note (n int CHECK (rated(n) > 0), m int GENERATED ALWAYS AS (rated(n)) STORED); CREATE UNIQUE INDEX by_rate ON note (rated(n))",
    second: "CREATE FUNCTION rate(n int) RETURNS int LANGUAGE sql IMMUTABLE RETURN n * 10; CREATE FUNCTION rated(n int) RETURNS int LANGUAGE sql IMMUTABLE RETURN rate(n);
        CREATE TABLE note (n int CHECK (rated(n) > 0), m int GENERATED ALWAYS AS (rated(n)) STORED); CREATE UNIQUE INDEX by_rate ON note (rated(n))",
    rows: "INSERT INTO note VALUES (1)",
    holds: "(SELECT m = 10 FROM note) AND EXISTS (SELECT FROM note WHERE rated(n) = 10)",
    ..
})]
#[case::a_serial_that_becomes_an_identity(Change {
    first: "CREATE TABLE note (id serial PRIMARY KEY)",
    second: "CREATE TABLE note (id bigint GENERATED BY DEFAULT AS IDENTITY PRIMARY KEY)",
    rows: "INSERT INTO note SELECT FROM generate_series(1, 5)",
    losses: &[(HazardKind::AlterColumnType, "public.note.id"), (HazardKind::DropSequence, "public.note_id_seq")],
    holds: "nextval('note_id_seq') = 6",
})]
#[case::an_identity_that_becomes_a_serial(Change {
    first: "CREATE TABLE note (id int GENERATED BY DEFAULT AS IDENTITY PRIMARY KEY)",
    second: "CREATE TABLE note (id serial PRIMARY KEY)",
    rows: "INSERT INTO note SELECT FROM generate_series(1, 5)",
    losses: &[(HazardKind::DropSequence, "public.note.id")],
    holds: "nextval('note_id_seq') = 6",
})]
#[case::numbers_for_rows_that_have_some(Change {
    first: "CREATE TABLE note (up int PRIMARY KEY, down int, year int)",
    second: "CREATE TABLE note (up int GENERATED ALWAYS AS IDENTITY PRIMARY KEY, down int NOT NULL, year int); CREATE SEQUENCE unasked OWNED BY note.year;
        CREATE SEQUENCE falling AS int INCREMENT -1 OWNED BY note.down; ALTER TABLE note ALTER down SET DEFAULT nextval('falling')",
    rows: "INSERT INTO note VALUES (7, -3, 2026)",
    holds: "nextval('note_up_seq') = 8 AND nextval('falling') = -4 AND nextval('unasked') = 1",
    ..
})]
#[case::another_type_under_a_predicate_and_an_expression(Change {
    first: "CREATE TABLE note (id int, size text); CREATE INDEX small ON note (id) WHERE size = '1'; CREATE INDEX lowered ON note (lower(size))",
    second: "CREATE TABLE note (id int, size int); CREATE INDEX small ON note (id) WHERE size = 1",
    rows: "INSERT INTO note VALUES (1, '1')",
    losses: &[(HazardKind::AlterColumnType, "public.note.size")],
    ..
})]
#[case::another_type_under_columns_that_postgresql_computes(Change {
    first: "CREATE TABLE note (n int, twice int GENERATED ALWAYS AS (n * 2) STORED NOT NULL, half int GENERATED ALWAYS AS (n / 2)); CREATE INDEX by_twice ON note (twice);
        CREATE VIEW page AS SELECT twice, half FROM note; COMMENT ON COLUMN note.twice IS 'kept'",
    second: "CREATE TABLE note (n bigint, twice int GENERATED ALWAYS AS (n * 2) STORED NOT NULL, half int GENERATED ALWAYS AS (n / 2)); CREATE INDEX by_twice ON note (twice);
        CREATE VIEW page AS SELECT twice, half FROM note; COMMENT ON COLUMN note.twice IS 'kept'",
    rows: "INSERT INTO note VALUES (4)",
    losses: &[(HazardKind::AlterColumnType, "public.note.n")],
    holds: "(SELECT twice = 8 AND half = 2 FROM note)",
})]
#[case::keys_that_gain_a_column(Change {
    first: "CREATE TABLE note (id int PRIMARY KEY, tenant int NOT NULL, code int, CONSTRAINT coded UNIQUE (code));
        COMMENT ON INDEX note_pkey IS 'its index'; COMMENT ON CONSTRAINT note_pkey ON note IS 'itself'",
    second: "CREATE TABLE note (id int, tenant int NOT NULL, code int, PRIMARY KEY (tenant, id), CONSTRAINT coded UNIQUE (code, tenant));
        COMMENT ON INDEX note_pkey IS 'its index'; COMMENT ON CONSTRAINT note_pkey ON note IS 'the constraint'",
    rows: "INSERT INTO note VALUES (1, 1, 1)",
    ..
})]
#[case::a_materialized_view_that_the_application_fills(Change {
    first: "CREATE TABLE sale (n int); CREATE MATERIALIZED VIEW kept AS SELECT n FROM sale WITH NO DATA; CREATE MATERIALIZED VIEW changed AS SELECT n FROM sale WITH NO DATA",
    second: "CREATE TABLE sale (n int); CREATE MATERIALIZED VIEW kept AS SELECT n FROM sale WITH NO DATA; CREATE MATERIALIZED VIEW changed AS SELECT n + 1 AS n FROM sale WITH NO DATA",
    rows: "INSERT INTO sale VALUES (1); REFRESH MATERIALIZED VIEW kept; REFRESH MATERIALIZED VIEW changed",
    holds: "(SELECT n FROM kept) = 1 AND (SELECT n FROM changed) = 2",
    ..
})]
#[case::rights_on_what_is_made_again(Change {
    first: "CREATE TABLE note (n int, k int, half int GENERATED ALWAYS AS (k / 2)); CREATE VIEW page AS SELECT n, k, 1 AS gone FROM note; CREATE FUNCTION rated() RETURNS int RETURN 1;
        GRANT SELECT ON page TO pg_monitor; GRANT UPDATE (n, gone) ON page TO pg_monitor; GRANT SELECT (half) ON note TO pg_monitor; REVOKE EXECUTE ON FUNCTION rated FROM PUBLIC;
        GRANT EXECUTE ON FUNCTION rated TO pg_monitor",
    second: "CREATE TABLE note (n int, k int, half int GENERATED ALWAYS AS (k / 2) STORED); CREATE VIEW page AS SELECT n, k FROM note; CREATE FUNCTION rated() RETURNS bigint RETURN 1;
        GRANT SELECT ON page TO pg_monitor; GRANT UPDATE (n) ON page TO pg_monitor; GRANT SELECT (half) ON note TO pg_monitor; REVOKE EXECUTE ON FUNCTION rated FROM PUBLIC;
        GRANT EXECUTE ON FUNCTION rated TO pg_monitor",
    rows: "INSERT INTO note VALUES (1, 2)",
    ..
})]
#[tokio::test]
async fn a_change_that_stops_after_any_step_goes_on_by_its_review_and_ends_as_the_second_schema_alone(#[case] change: Change) -> Result<(), Box<dyn Error>> {
    settle(&SharedServer::of_this_run()?, change).await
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
            "",
            "CREATE FUNCTION f(a int, b int) RETURNS int IMMUTABLE RETURN a; CREATE TABLE t (n int); CREATE INDEX i ON t (f(n, 1))",
            "CREATE FUNCTION f(a int, b int DEFAULT 2) RETURNS int IMMUTABLE RETURN a; CREATE TABLE t (n int); CREATE INDEX i ON t (f(n, 1))",
        ),
        ("", "CREATE FUNCTION f(a int, b int DEFAULT 2) RETURNS int RETURN a; CREATE VIEW v AS SELECT f(1)", "CREATE FUNCTION f(a int, b int) RETURNS int RETURN a; CREATE VIEW v AS SELECT f(1, 2)"),
        ("", "CREATE FUNCTION f(int) RETURNS int RETURN 1", "CREATE PROCEDURE f(int) LANGUAGE sql BEGIN ATOMIC SELECT 1; END"),
        ("", "CREATE FUNCTION f(int) RETURNS int RETURN 1; CREATE TABLE t (a int DEFAULT f(1))", "CREATE FUNCTION f(int) RETURNS bigint RETURN 1; CREATE TABLE t (a int DEFAULT f(1))"),
        (
            "",
            "CREATE FUNCTION f(int, int) RETURNS int IMMUTABLE RETURN $1 + $2; CREATE AGGREGATE g(int) (SFUNC = f, STYPE = int); CREATE VIEW v AS SELECT g(1)",
            "CREATE FUNCTION f(int, int) RETURNS int IMMUTABLE RETURN $1 + $2; CREATE AGGREGATE g(int) (SFUNC = f, STYPE = int, INITCOND = '1'); CREATE VIEW v AS SELECT g(1)",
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
        ("", "CREATE SEQUENCE s AS int; CREATE TABLE t (a int, b int); ALTER SEQUENCE s OWNED BY t.a", "CREATE SEQUENCE s INCREMENT 5; CREATE TABLE t (a int, b int); ALTER SEQUENCE s OWNED BY t.b"),
        ("", "CREATE TABLE p (a int); CREATE TABLE c (b int) INHERITS (p)", "CREATE TABLE p (a int CHECK (a > 0), z int NOT NULL DEFAULT 1); CREATE TABLE c (b int) INHERITS (p)"),
    ];
    let server = SharedServer::of_this_run()?;
    let settling = stream::iter(CHANGES).map(async |&(shared, first, second)| {
        let [first, second] = [first, second].map(|schema| format!("{shared}{schema}"));
        let (live, alone) = both(database(&server, "small", &first), database(&server, "alone", &second)).await?;
        let changes = catalog(&live).await?.changes(&catalog(&alone).await?, &Retention { .. })?;
        apply(&live, &changes).await?;
        let (held, wanted) = both(definition(&server, &live), definition(&server, &alone)).await?;
        assert_eq!(held, wanted, "what pg_dump reads after {changes}, or of the second schema alone");
        both(server.drop_database(&live), server.drop_database(&alone)).await?;
        Ok::<_, Box<dyn Error>>(())
    });
    settling.buffer_unordered(8).collect::<Vec<_>>().await.into_iter().collect()
}

#[tokio::test]
async fn a_first_schema_in_which_every_table_refers_to_another_resumes_between_its_groups() -> Result<(), Box<dyn Error>> {
    let server = SharedServer::of_this_run()?;
    let tables = (1..80).map(|table| format!("CREATE TABLE stock_{table} (id int PRIMARY KEY, former int REFERENCES stock_{}); CREATE INDEX former_{table} ON stock_{table} (former);", table - 1));
    let sql = core::iter::once("CREATE TABLE stock_0 (id int PRIMARY KEY);".to_owned()).chain(tables).collect::<String>();
    let (live, alone) = both(database(&server, "first", "SELECT 1"), database(&server, "alone", &sql)).await?;
    let declared = catalog(&alone).await?;
    let reviewed = catalog(&live).await?.changes(&declared, &Retention { .. })?;
    assert!(reviewed.steps.len() > 1 && reviewed.steps.iter().all(|step| matches!(step, Step::Transaction { .. })), "{} steps for a schema without rows", reviewed.steps.len());
    for (done, step) in (1..).zip(&reviewed.steps) {
        run(&live, step).await?;
        let left = catalog(&live).await?.remaining_changes(&declared, &Retention { .. }, &reviewed)?;
        assert_eq!(left.as_ref().map(|left| left.steps.as_slice()), reviewed.steps.get(done..), "what is left after step {done}");
    }
    assert_eq!(definition(&server, &live).await?, definition(&server, &alone).await?, "what pg_dump reads of either");
    both(server.drop_database(&live), server.drop_database(&alone)).await?;
    Ok(())
}

#[tokio::test]
async fn an_index_outlives_a_new_name_and_a_key_outlives_the_columns_beside_it() -> Result<(), Box<dyn Error>> {
    const FIRST: &str = "CREATE TABLE orders (id int PRIMARY KEY, total int, code int, fax text NOT NULL); CREATE INDEX a ON orders (total); CREATE INDEX b ON orders (code)";
    const SECOND: &str = "CREATE TABLE orders (id int PRIMARY KEY, total int, code int); CREATE INDEX b ON orders (total); CREATE INDEX c ON orders (code)";
    let server = SharedServer::of_this_run()?;
    let (live, alone) = both(database(&server, "named", FIRST), database(&server, "alone", SECOND)).await?;
    let before = text(&live, FILES).await?;
    apply(&live, &catalog(&live).await?.changes(&catalog(&alone).await?, &Retention { .. })?).await?;
    assert_eq!(definition(&server, &live).await?, definition(&server, &alone).await?, "what pg_dump reads of either");
    assert_eq!(text(&live, FILES).await?, before, "the files of the three indexes");
    both(server.drop_database(&live), server.drop_database(&alone)).await?;
    Ok(())
}

#[tokio::test]
async fn tables_without_a_relation_change_in_transactions_of_their_own() -> Result<(), Box<dyn Error>> {
    const FIRST: &str = "CREATE TABLE orders (id int PRIMARY KEY); CREATE TABLE reading (id int); CREATE TABLE line (n int)";
    const SECOND: &str = "CREATE TABLE orders (id bigint PRIMARY KEY); CREATE TABLE reading (id int, drawn float DEFAULT random()); CREATE TABLE line (n int, o bigint REFERENCES orders)";
    let server = SharedServer::of_this_run()?;
    let (live, alone) = both(database(&server, "apart", FIRST), database(&server, "alone", SECOND)).await?;
    let changes = catalog(&live).await?.changes(&catalog(&alone).await?, &Retention { .. })?;
    let named = |step: &Step| ["orders", "reading", "line"].into_iter().filter(|table| step.statements().any(|statement| statement.contains(&format!("TABLE public.{table} ")))).collect::<Vec<_>>();
    let transactions = changes.steps.iter().filter(|step| matches!(step, Step::Transaction { .. })).map(named).collect::<BTreeSet<_>>();
    assert_eq!(transactions, [vec!["orders", "line"], vec!["reading"]].into(), "tables that wait for one another in {changes}");
    both(server.drop_database(&live), server.drop_database(&alone)).await?;
    Ok(())
}

#[tokio::test]
async fn a_constraint_that_locks_the_tables_of_a_domain_while_it_reads_them_waits_no_longer_than_a_transaction() -> Result<(), Box<dyn Error>> {
    let server = SharedServer::of_this_run()?;
    let live = database(&server, "domain", "CREATE DOMAIN size AS int; CREATE TABLE note (n size)").await?;
    let held = catalog(&live).await?;
    sqlx::raw_sql("ALTER DOMAIN size ADD CONSTRAINT positive CHECK (value > 0)").execute(&live).await?;
    let changes = held.changes(&catalog(&live).await?, &Retention { .. })?;
    assert!(matches!(changes.steps.as_slice(), [Step::Transaction { work: Work::Definition, .. }, Step::Transaction { work: Work::Scan, .. }]), "{:?}", changes.steps);
    Ok(server.drop_database(&live).await?)
}

// --- [EXPOSURE]

#[tokio::test]
async fn rows_that_a_change_shows_to_more_readers_are_named_by_the_object_that_shows_them() -> Result<(), Box<dyn Error>> {
    const OPEN: &str =
        "CREATE TABLE note (id int, owner name); CREATE TABLE tag (id int); CREATE FUNCTION mine() RETURNS int STABLE RETURN 1; CREATE FUNCTION own() RETURNS int STABLE RETURN mine(); ";
    const GUARDED: &str = "ALTER TABLE note ENABLE ROW LEVEL SECURITY; CREATE POLICY p ON note USING (id = own()); ";
    const COUNT: &str = "RETURNS bigint LANGUAGE sql SECURITY DEFINER";
    let count = |name: &str, body: &str| format!("CREATE FUNCTION {name}() {COUNT} {body}; ");
    let [text, atomic, other] = [count("counted", "AS 'SELECT count(*) FROM note'"), count("counted", "RETURN (SELECT count(*) FROM note)"), count("counted", "RETURN (SELECT count(*) FROM tag)")];
    let changes: [(&str, &str, &[&str]); 22] = [
        (GUARDED, "", &["note"]),
        (GUARDED, "ALTER TABLE note ENABLE ROW LEVEL SECURITY; CREATE POLICY p ON note USING (id = 2)", &["note.p"]),
        (GUARDED, &format!("{GUARDED} CREATE POLICY q ON note FOR UPDATE USING (true)"), &["note.q"]),
        (GUARDED, &format!("{GUARDED} CREATE POLICY q ON note FOR INSERT WITH CHECK (true)"), &[]),
        (&format!("{GUARDED} CREATE POLICY q ON note AS RESTRICTIVE USING (id > 0); ALTER TABLE note FORCE ROW LEVEL SECURITY"), GUARDED, &["note", "note.q"]),
        (GUARDED, &format!("{GUARDED} CREATE POLICY q ON note AS RESTRICTIVE USING (id > 0)"), &[]),
        (GUARDED, "ALTER TABLE note ENABLE ROW LEVEL SECURITY", &[]),
        ("", GUARDED, &[]),
        (GUARDED, &format!("{GUARDED} CREATE OR REPLACE FUNCTION mine() RETURNS int STABLE RETURN 2"), &["note.p"]),
        (GUARDED, &format!("{GUARDED} CREATE VIEW page AS SELECT id FROM note"), &["page"]),
        (GUARDED, &format!("{GUARDED} CREATE MATERIALIZED VIEW page AS SELECT id FROM note"), &["page"]),
        (GUARDED, &format!("{GUARDED} CREATE VIEW page WITH (security_invoker) AS SELECT id FROM note; CREATE VIEW front AS SELECT id FROM page"), &[]),
        (&format!("{GUARDED} CREATE VIEW page AS SELECT id FROM note"), &format!("{GUARDED} CREATE VIEW page AS SELECT id FROM note; CREATE VIEW front AS SELECT id FROM page"), &["front"]),
        ("CREATE VIEW page AS SELECT id FROM note", &format!("{GUARDED} CREATE VIEW page AS SELECT id FROM note"), &["page"]),
        ("CREATE VIEW page WITH (security_invoker) AS SELECT id FROM note", "CREATE VIEW page AS SELECT id FROM note", &["page"]),
        ("CREATE VIEW page WITH (security_barrier) AS SELECT id FROM note", "CREATE VIEW page AS SELECT id FROM note", &["page"]),
        (GUARDED, &format!("{GUARDED}{text}"), &["counted()"]),
        (GUARDED, &format!("{GUARDED}{atomic}"), &["counted()"]),
        (GUARDED, &format!("{GUARDED}{other}"), &[]),
        ("", &text, &[]),
        (&text, &format!("{GUARDED}{text}"), &["counted()"]),
        (&format!("{GUARDED}{text}"), &format!("{GUARDED}{text} CREATE TABLE line (n int)"), &[]),
    ];
    let server = SharedServer::of_this_run()?;
    let empty = database(&server, "exposure", OPEN).await?;
    for (first, second, exposed) in changes {
        let [live, declared] = [described(&empty, first).await?, described(&empty, second).await?];
        let expected = exposed.iter().map(|path| Hazard { kind: HazardKind::ExposeRows, path: format!("public.{path}") }).collect::<BTreeSet<_>>();
        assert_eq!(live.changes(&declared, &Retention { .. })?.hazards, expected, "rows shown by {second}, after {first}");
    }
    Ok(server.drop_database(&empty).await?)
}

// --- [VERSIONS]

#[tokio::test]
async fn a_version_in_service_keeps_what_it_names_while_the_next_one_writes_and_leaves_nothing_behind() -> Result<(), Box<dyn Error>> {
    const FORMER: &str = "
        CREATE TYPE mood AS ENUM ('good'); CREATE FUNCTION touch() RETURNS trigger LANGUAGE plpgsql AS 'BEGIN RETURN NEW; END';
        CREATE TABLE orders (id int PRIMARY KEY, total int, fax text NOT NULL CHECK (length(fax) < 9), UNIQUE (total, fax)); CREATE INDEX by_fax ON orders (fax);
        CREATE TABLE note (id serial, feeling mood); CREATE TRIGGER touched BEFORE INSERT ON note FOR EACH ROW EXECUTE FUNCTION touch(); CREATE VIEW page AS SELECT id, fax FROM orders";
    const NEXT: &str = "CREATE TABLE orders (id int PRIMARY KEY, total int, remark text)";
    let server = SharedServer::of_this_run()?;
    let (live, alone) = both(database(&server, "serving", FORMER), database(&server, "alone", NEXT)).await?;
    let (former, declared) = (catalog(&live).await?, catalog(&alone).await?);
    let versions = BTreeMap::from([("former".to_owned(), former.interface())]);
    let losses = hazards(&[(HazardKind::DropColumn, "public.orders.fax"), (HazardKind::DropTable, "public.note"), (HazardKind::DropType, "public.mood")]);
    let changes = former.changes(&declared, &Retention { versions: &versions, .. })?;
    assert_eq!(changes.hazards, losses, "losses that need approval before their drop waits");
    let relaxed = changes.dispositions.iter().filter(|(_, disposition)| **disposition == Disposition::Relaxed).map(|(id, _)| id.clone()).collect::<Vec<_>>();
    assert_eq!(relaxed, [id(Kind::Constraint, "public.orders.orders_fax_check"), id(Kind::Constraint, "public.orders.orders_fax_not_null")], "what would refuse a row of the next version");
    assert!(changes.dispositions.values().all(|disposition| !matches!(disposition, Disposition::Dropped)), "{:?}", changes.dispositions);
    apply(&live, &changes).await?;
    sqlx::raw_sql("INSERT INTO orders (id, total, remark) VALUES (1, 5, 'next'), (2, 5, 'next')").execute(&live).await?;
    sqlx::raw_sql("INSERT INTO orders (id, total, fax) VALUES (3, 5, '0911'); INSERT INTO note (feeling) VALUES ('good')").execute(&live).await?;
    assert_eq!(text(&live, "SELECT string_agg(concat_ws(' ', id, fax), ', ' ORDER BY id) FROM page").await?, "1, 2, 3 0911", "rows of both versions in the view of the former one");
    let retired = catalog(&live).await?.changes(&declared, &Retention { .. })?;
    assert_eq!(retired.hazards, losses, "losses once nobody names them");
    apply(&live, &retired).await?;
    assert_eq!(definition(&server, &live).await?, definition(&server, &alone).await?, "what pg_dump reads of either");
    both(server.drop_database(&live), server.drop_database(&alone)).await?;
    Ok(())
}

#[tokio::test]
async fn a_declared_schema_that_could_not_live_with_what_stays_is_refused_with_the_object_at_fault() -> Result<(), Box<dyn Error>> {
    const HELD: &str = "CREATE TYPE mood AS ENUM ('good', 'bad'); CREATE TABLE note (feeling mood); CREATE FUNCTION near(int, int) RETURNS bool IMMUTABLE RETURN true;
        CREATE FUNCTION place(int) RETURNS int IMMUTABLE RETURN $1 % 4; CREATE TABLE seat (n int) PARTITION BY LIST (place(n))";
    let server = SharedServer::of_this_run()?;
    let live = database(&server, "refused", HELD).await?;
    let held = catalog(&live).await?;
    let versions = BTreeMap::from([("former".to_owned(), held.interface())]);
    let excluded = BTreeSet::from([id(Kind::Column, "public.note.hand"), id(Kind::Constraint, "public.note.note_hand_not_null")]);
    let refused = [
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
    for (declaration, by_hand, fault) in refused {
        let (declared, live) = (described(&live, declaration).await?, described(&live, by_hand).await?);
        let conflict = live.changes(&declared, &Retention { versions: &versions, excluded: &excluded, .. }).err().ok_or(declaration)?;
        let named = match &conflict {
            Conflict::Dependent { object, .. } | Conflict::Occupied { object, .. } => object.to_string(),
            Conflict::Unsupported(objects) => objects.first().clone(),
            Conflict::Obstructed(obstacles) => obstacles.first().object.to_string(),
            Conflict::Reserved(_) | Conflict::Cycle(_) => String::new(),
        };
        assert_eq!(named, fault, "the object at fault for {declaration}, as {conflict}");
    }
    Ok(server.drop_database(&live).await?)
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
    let changed = |from: &str, to: &str| Reason::Changed { from: from.to_owned(), to: to.to_owned() };
    let (column, constraint) = (|name: &str| id(Kind::Column, &format!("public.orders.{name}")), |name: &str| id(Kind::Constraint, &format!("public.orders.{name}")));
    let answers: [(&str, Option<(Id, Reason)>); 41] = [
        ("ALTER TABLE orders ADD extra int NOT NULL DEFAULT 1 CHECK (extra > 0), ADD code text UNIQUE; CREATE TABLE tag (id int)", None),
        ("ALTER TABLE orders ADD extra int, ADD UNIQUE (amount, extra)", None),
        ("ALTER TABLE orders ADD UNIQUE (id, amount)", None),
        ("ALTER TABLE orders ADD CONSTRAINT lowest CHECK (amount > 0) NOT ENFORCED", None),
        ("CREATE TRIGGER touched BEFORE UPDATE ON orders FOR EACH ROW EXECUTE FUNCTION touch(); ALTER TABLE orders DISABLE TRIGGER touched", None),
        ("CREATE POLICY shared ON orders USING (amount = 1)", None),
        ("ALTER TABLE orders RENAME TO bill; CREATE VIEW orders WITH (security_invoker) AS SELECT id, note, amount, feeling, mail, place FROM bill", None),
        ("CREATE TABLE tag (o bigint REFERENCES orders ON DELETE CASCADE ON UPDATE CASCADE)", None),
        ("ALTER TABLE orders DROP note", Some((column("note"), Reason::Missing))),
        ("ALTER TABLE orders ALTER amount TYPE bigint", Some((column("amount"), changed("integer", "bigint")))),
        ("ALTER TABLE orders ALTER note DROP DEFAULT", Some((column("note"), changed("with a default", "without a default")))),
        ("ALTER TABLE orders ALTER id SET GENERATED ALWAYS", Some((column("id"), changed("an identity that takes values", "generated always")))),
        (
            "DROP FUNCTION total; CREATE FUNCTION total(int, int DEFAULT 1) RETURNS bigint LANGUAGE sql AS 'SELECT 1::bigint'",
            Some((id(Kind::Routine, "public.total(integer,integer)"), changed("(integer, integer) RETURNS integer", "(integer, integer) RETURNS bigint"))),
        ),
        ("ALTER TABLE orders ADD extra int NOT NULL", Some((column("extra"), Reason::Restricts))),
        ("ALTER TABLE orders ALTER amount SET NOT NULL", Some((column("amount"), Reason::Restricts))),
        ("ALTER TABLE orders ADD CONSTRAINT lowest CHECK (amount > 0) NOT VALID", Some((constraint("lowest"), Reason::Restricts))),
        ("ALTER TABLE orders ADD extra int, ADD CONSTRAINT one UNIQUE NULLS NOT DISTINCT (amount, extra)", Some((constraint("one"), Reason::Restricts))),
        ("CREATE UNIQUE INDEX one ON orders (amount) WHERE note = 'x'", Some((id(Kind::Index, "public.one"), Reason::Restricts))),
        ("CREATE TRIGGER touched BEFORE UPDATE ON orders FOR EACH ROW EXECUTE FUNCTION touch()", Some((id(Kind::Trigger, "public.orders.touched"), Reason::Restricts))),
        ("CREATE POLICY few ON orders AS RESTRICTIVE USING (amount = 1)", Some((id(Kind::Policy, "public.orders.few"), Reason::Restricts))),
        ("DROP POLICY own ON orders", Some((id(Kind::Policy, "public.orders.own"), Reason::Restricts))),
        ("ALTER TABLE line ENABLE ROW LEVEL SECURITY", Some((id(Kind::RowSecurity, "public.line"), Reason::Restricts))),
        ("ALTER TABLE orders ALTER note DROP NOT NULL", Some((column("note"), Reason::Widens))),
        ("ALTER TYPE mood ADD VALUE 'fine'", Some((id(Kind::Type, "public.mood"), Reason::Widens))),
        ("CREATE TABLE tag (o bigint CONSTRAINT kept REFERENCES orders)", Some((id(Kind::Constraint, "public.tag.kept"), Reason::Widens))),
        ("CREATE UNIQUE INDEX one ON orders (mail, amount)", None),
        ("CREATE UNIQUE INDEX one ON orders (mail) WHERE amount = 1", None),
        ("ALTER TABLE orders DROP CONSTRAINT mails; CREATE UNIQUE INDEX one ON orders (mail)", None),
        ("CREATE UNIQUE INDEX one ON orders (lower(mail))", Some((id(Kind::Index, "public.one"), Reason::Restricts))),
        ("ALTER TABLE orders ADD extra int, ADD CONSTRAINT one UNIQUE (amount) INCLUDE (extra)", Some((constraint("one"), Reason::Restricts))),
        ("ALTER TABLE orders ADD CONSTRAINT one EXCLUDE USING gist (int4range(place, amount) WITH &&)", Some((constraint("one"), Reason::Restricts))),
        ("ALTER TABLE orders DROP CONSTRAINT places, ADD CONSTRAINT places UNIQUE (place)", Some((constraint("places"), Reason::Restricts))),
        ("ALTER TABLE line DROP CONSTRAINT ordered, ADD CONSTRAINT ordered FOREIGN KEY (n) REFERENCES orders", Some((id(Kind::Constraint, "public.line.ordered"), Reason::Restricts))),
        ("ALTER TABLE orders FORCE ROW LEVEL SECURITY", Some((id(Kind::ForcedRowSecurity, "public.orders"), Reason::Restricts))),
        ("CREATE DOMAIN given AS text NOT NULL; CREATE DOMAIN said AS given; ALTER TABLE orders ADD extra said", Some((column("extra"), Reason::Restricts))),
        (
            "DROP FUNCTION total; CREATE FUNCTION total(int, int) RETURNS int LANGUAGE sql AS 'SELECT 1'",
            Some((id(Kind::Routine, "public.total(integer,integer)"), changed("with 1 defaults", "with 0 defaults"))),
        ),
        (
            "ALTER TABLE orders RENAME TO bill; CREATE VIEW orders WITH (security_invoker) AS SELECT id, note, amount + 0 AS amount, feeling, mail, place FROM bill",
            Some((column("amount"), changed("without a default", "generated always"))),
        ),
        ("ALTER TABLE orders DROP CONSTRAINT mails", Some((constraint("mails"), Reason::Widens))),
        ("ALTER TABLE line DROP CONSTRAINT ordered", Some((id(Kind::Constraint, "public.line.ordered"), Reason::Widens))),
        ("ALTER TABLE line DROP CONSTRAINT ordered, ADD CONSTRAINT ordered FOREIGN KEY (n) REFERENCES orders ON DELETE SET NULL", None),
        ("ALTER SEQUENCE line_s_seq RENAME TO counted", Some((id(Kind::Sequence, "public.line_s_seq"), Reason::Missing))),
    ];
    let server = SharedServer::of_this_run()?;
    let live = database(&server, "answers", FORMER).await?;
    let former = catalog(&live).await?.interface();
    for (change, expected) in answers {
        let mut transaction = live.begin().await?;
        sqlx::raw_sql(change).execute(&mut *transaction).await?;
        let found = former.compatibility(&Catalog::read(&mut transaction, &Scope { .. }).await?.interface(), &BTreeSet::new());
        transaction.rollback().await?;
        let (is_compatible, obstacles) = match found {
            Compatibility::Compatible { widened } => (true, widened),
            Compatibility::Incompatible(obstacles) => (false, obstacles.into_iter().collect()),
            Compatibility::Unrecorded => return Err("an interface that was just read is recorded".into()),
        };
        let expected = (expected.as_ref().is_none_or(|(object, reason)| *reason == Reason::Widens || object.kind == Kind::Sequence), expected.into_iter().collect::<Vec<_>>());
        assert_eq!((is_compatible, obstacles.into_iter().map(|obstacle| (obstacle.object, obstacle.reason)).collect::<Vec<_>>()), expected, "the former version after {change}");
    }
    Ok(server.drop_database(&live).await?)
}

// --- [PARTITIONS]

#[tokio::test]
async fn partitions_that_somebody_else_makes_and_retires_are_no_part_of_a_change() -> Result<(), Box<dyn Error>> {
    const PARENTS: &str = r#"CREATE TABLE "Events" (at date) PARTITION BY RANGE (at); CREATE TABLE own (at date) PARTITION BY RANGE (at)"#;
    const PARTITIONS: &str = r#"
        CREATE TABLE june PARTITION OF "Events" FOR VALUES FROM ('2026-06-01') TO ('2026-07-01'); CREATE TABLE may PARTITION OF "Events" FOR VALUES FROM ('2026-05-01') TO ('2026-06-01');
        CREATE TABLE own_may PARTITION OF own FOR VALUES FROM ('2026-05-01') TO ('2026-06-01'); COMMENT ON TABLE may IS '{"retired_from": {"schema": "public", "name": "Events"}}';
        ALTER TABLE "Events" DETACH PARTITION may"#;
    let server = SharedServer::of_this_run()?;
    let (live, alone) = both(database(&server, "partitions", PARENTS), database(&server, "alone", PARENTS)).await?;
    sqlx::raw_sql(PARTITIONS).execute(&live).await?;
    let scope = Scope { partitioned: &[r#"public."Events""#], .. };
    let (held, declared) = (Catalog::read(&mut *live.acquire().await?, &scope).await?, Catalog::read(&mut *alone.acquire().await?, &scope).await?);
    let changes = held.changes(&declared, &Retention { .. })?;
    assert_eq!(changes.hazards, hazards(&[(HazardKind::DropTable, "public.own_may")]), "tables that leave, of a partition in place, a detached one and one the schema itself owns");
    both(server.drop_database(&live), server.drop_database(&alone)).await?;
    Ok(())
}

#[tokio::test]
async fn two_thousand_tables_are_compared_by_the_one_that_differs() -> Result<(), Box<dyn Error>> {
    const TABLES: &str = "DO $$ BEGIN FOR number IN 1..2000 LOOP
        EXECUTE format('CREATE TABLE stock_%s (id bigint PRIMARY KEY, name text NOT NULL, note text DEFAULT ''none'')', number); COMMIT;
    END LOOP; END $$";
    let server = SharedServer::of_this_run()?;
    let live = database(&server, "stock", TABLES).await?;
    let held = catalog(&live).await?;
    sqlx::raw_sql("ALTER TABLE stock_7 ADD COLUMN size int").execute(&live).await?;
    let statements = held.changes(&catalog(&live).await?, &Retention { .. })?.statements().cloned().collect::<Vec<_>>();
    assert_eq!(statements, ["ALTER TABLE public.stock_7 ADD COLUMN size integer"], "the change between two schemas of two thousand tables");
    Ok(server.drop_database(&live).await?)
}
