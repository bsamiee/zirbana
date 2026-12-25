use core::error::Error;
use core::num::NonZero;
use std::collections::{BTreeMap, BTreeSet};
use std::io;
use std::path::PathBuf;

use bollard::models::ExecConfig;
use futures::{StreamExt, TryStreamExt, stream};
use secrecy::ExposeSecret;
use serde_json::json;
use zirbana::hosting::{ResourceKind, ServiceKind};
use zirbana_jobs::postgres::schema::Schema;
use zirbana_postgres::docker::Container;
use zirbana_postgres::roles::RoleNames;
use zirbana_postgres::schema::Declaration;
use zirbana_postgres::schema::changes::{HazardKind, Lock, Work};
use zirbana_postgres::schema::installation::{is_current, reconcile};
use zirbana_postgres::{DatabaseChange, DatabaseSpec, Endpoints, Server, ServerSpec};

use super::worker::{Failed, lease, leased, on, stored};
use crate::support::services::{LocalServices, endpoints, shared};

// --- [VALUES] --------------------------------------------------------------------------

const NUMBERED: &str = "
CREATE SCHEMA shop;
CREATE DOMAIN shop.amount AS int DEFAULT 1201 CHECK (VALUE < 1201);
CREATE SEQUENCE shop.numbers INCREMENT BY 1201;
CREATE TYPE shop.parcel AS (code varchar(1201));
CREATE FUNCTION shop.ceiling() RETURNS int LANGUAGE sql RETURN 1201;
CREATE FUNCTION shop.touch() RETURNS trigger LANGUAGE plpgsql AS 'BEGIN RETURN NEW; END';
CREATE AGGREGATE shop.summed(int) (SFUNC = int4pl, STYPE = int, INITCOND = '1201');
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
CREATE VIEW shop.recent AS SELECT id FROM shop.orders WHERE total > 1201;
CREATE MATERIALIZED VIEW shop.daily AS SELECT id FROM shop.orders WHERE total > 1201;
CREATE INDEX daily_id ON shop.daily (id);
CREATE TRIGGER touched BEFORE UPDATE ON shop.orders FOR EACH ROW WHEN (NEW.total > 1201) EXECUTE FUNCTION shop.touch();
CREATE RULE kept AS ON DELETE TO shop.orders WHERE OLD.total > 1201 DO INSTEAD NOTHING;
CREATE POLICY reading ON shop.orders USING (total < 1201);
";

const SHOP: &str = "
CREATE TABLE orders (id bigint PRIMARY KEY, total int, code text);
CREATE VIEW recent AS SELECT id FROM orders;
CREATE FUNCTION touch() RETURNS trigger LANGUAGE plpgsql AS 'BEGIN RETURN NEW; END';
";

// --- [TESTS] ---------------------------------------------------------------------------

#[tokio::test]
async fn a_comparison_states_its_statements_and_what_waits_for_their_locks() -> Result<(), Box<dyn Error>> {
    let case = LocalServices::new("host-locks").await?;
    fs_err::create_dir_all(case.host.root.join("shop/sql"))?;
    fs_err::write(case.host.root.join("shop/sql/schema.sql"), SHOP)?;
    case.apply(json!({"shop": {"db": {"postgres": {"structure": "sql"}}}}), shared(ResourceKind::Postgres, &[])).await?;
    let held = case.stored(ServiceKind::RelationalDatabase).await?;
    let name = zirbana_placement::catalog::instance(ServiceKind::RelationalDatabase);
    let container = Some(Container { docker: &case.docker, project: &case.project, name: name.as_ref() });
    let server = Server { endpoints: Endpoints { container, pooler: None, ..endpoints(&held)? }, owner: "zirbana", reserved_schemas: &["jobs"], concurrency: NonZero::<usize>::MIN, .. };
    let (roles, extensions, settings, allowed) = (RoleNames::derived("shop_db"), BTreeMap::new(), BTreeMap::new(), BTreeSet::from([HazardKind::AlterColumnType]));
    let compared = async |sql: &str| {
        let files = BTreeMap::from([(PathBuf::from("schema.sql"), sql.as_bytes().to_vec())]);
        let schema = Some(Declaration { files: &files, allowed_hazards: &allowed, .. });
        let databases = [DatabaseSpec { name: "shop_db", roles: &roles, extensions: &extensions, settings: &settings, schema, replicas: 1, .. }];
        let spec = ServerSpec { databases: &databases, logins: &[], recorded: const { &BTreeMap::new() } };
        let (observed, unread) = server.observe(&spec, &BTreeMap::new()).await?;
        let (plan, failed) = server.plan(&spec, &observed, unread).await;
        failed.into_values().next().map_or(Ok(()), Err)?;
        let compared = plan.changes.into_iter().find_map(|change| if let DatabaseChange::ApplySchema { compared, .. } = change { compared } else { None });
        Ok::<_, Box<dyn Error>>(compared.transpose().map_err(io::Error::other)?)
    };
    assert_eq!(compared(SHOP).await?, None, "an applied folder changes nothing");
    let orders = |reads, work| vec![Lock { relation: "public.orders".to_owned(), reads, work }];
    let edits = [
        ("ALTER TABLE orders ADD COLUMN note text;", orders(true, Work::Definition)),
        ("ALTER TABLE orders ADD COLUMN drawn float DEFAULT random();", orders(true, Work::Rewrite)),
        ("ALTER TABLE orders ADD CONSTRAINT single EXCLUDE USING btree (code WITH =);", orders(true, Work::Scan)),
        ("ALTER TABLE orders ADD CONSTRAINT positive CHECK (total > 0);", orders(true, Work::Definition)),
        ("CREATE INDEX by_code ON orders (code);", Vec::new()),
        ("CREATE TRIGGER touched BEFORE UPDATE ON orders FOR EACH ROW EXECUTE FUNCTION touch();", orders(false, Work::Definition)),
        ("CREATE TABLE line (id bigint REFERENCES orders);", orders(false, Work::Definition)),
        ("CREATE FUNCTION twice(int) RETURNS int LANGUAGE sql RETURN $1 * 2;", Vec::new()),
    ];
    let answers = stream::iter(&edits).map(async |(edit, _)| compared(&format!("{SHOP}{edit}")).await).buffered(4).try_collect::<Vec<_>>().await?;
    for ((edit, expected), found) in edits.into_iter().zip(answers) {
        let found = found.ok_or("the edit changes the schema")?;
        assert_eq!(found.locks, Ok(expected), "{edit} as {}", found.changes);
    }
    let widened = compared(&SHOP.replace("total int", "total bigint")).await?.ok_or("the edit changes the schema")?;
    assert_eq!((widened.changes.hazards.iter().map(ToString::to_string).collect::<Vec<_>>(), widened.locks), (vec!["alter-column-type at public.orders.total".to_owned()], Ok(orders(true, Work::Rewrite))));
    Ok(())
}

#[tokio::test]
async fn a_changed_declaration_reaches_every_kind_of_object() -> Result<(), Box<dyn Error>> {
    let case = LocalServices::new("host-comparison").await?;
    fs_err::create_dir_all(case.host.root.join("shop/sql"))?;
    let applied = async |sql: &str| {
        fs_err::write(case.host.root.join("shop/sql/schema.sql"), sql)?;
        let structure = json!({"folder": "sql", "allow": ["alter-column-type"]});
        case.apply(json!({"shop": {"db": {"postgres": {"structure": structure}}}}), shared(ResourceKind::Postgres, &[])).await?;
        let held = case.stored(ServiceKind::RelationalDatabase).await?;
        let command = ["pg_dump", "--username=postgres", "--schema-only", "--schema=shop", "--restrict-key=shop", "shop_db"].map(str::to_owned);
        let password = format!("PGPASSWORD={}", endpoints(&held)?.password.expose_secret());
        let dump = ExecConfig { cmd: Some(command.into()), env: Some(vec![password]), ..ExecConfig::default() };
        Ok::<_, Box<dyn Error>>(String::from_utf8(case.docker.output(&case.container(ServiceKind::RelationalDatabase), dump).await?)?)
    };
    let declared = applied(NUMBERED).await?;
    let changed = applied(&NUMBERED.replace("1201", "1307")).await?;
    let differing = declared.replace("1201", "1307").lines().zip(changed.lines()).filter(|(wanted, held)| wanted != held).map(|(_, held)| held.to_owned()).collect::<Vec<_>>();
    assert_eq!((differing, changed.lines().count()), (Vec::new(), declared.lines().count()));
    Ok(())
}

#[tokio::test]
async fn a_declared_schema_repairs_drift_without_reissuing_jobs_or_deliveries() -> Result<(), Failed> {
    on("comparison", async |server| {
        stored(server, "schema", async |pool| {
            let definition = Schema::default().definition();
            let declared = definition.schema_objects();
            let mut connection = pool.acquire().await?;
            reconcile(&mut connection, &declared).await?;
            sqlx::query(r#"SELECT jobs.send('uploads', '{"n":3}')"#).execute(pool).await?;
            let (id, delivery) = leased(pool, "uploads", "1 day").await?;
            let origin = sqlx::query_scalar::<_, String>("SELECT origin::text FROM jobs.installation").fetch_one(pool).await?;
            sqlx::raw_sql(
                "DROP INDEX jobs.job_ready; DROP TABLE jobs.worker_version; \
                 ALTER TABLE jobs.consumer_group DROP COLUMN dropped_records; ALTER TABLE jobs.job ALTER COLUMN attempt SET DEFAULT 9; \
                 ALTER FUNCTION jobs.send(text, json, text, interval, jsonb) IMMUTABLE",
            )
            .execute(&mut *connection)
            .await?;
            assert_eq!(is_current(&mut connection, &declared).await?, Some(false));
            reconcile(&mut connection, &declared).await?;
            reconcile(&mut connection, &declared).await?;
            let objects = sqlx::query_as::<_, (bool, bool, String)>(
                "SELECT to_regclass('jobs.job_ready') IS NOT NULL,
                 (SELECT provolatile = 'v' FROM pg_proc WHERE oid = 'jobs.send(text,json,text,interval,jsonb)'::regprocedure), origin::text FROM jobs.installation",
            )
            .fetch_one(&mut *connection)
            .await?;
            let kept = sqlx::query_as::<_, (String, String, i32, String)>("SELECT id::text, delivery::text, attempt, message->>'n' FROM jobs.job WHERE finished_at IS NULL")
                .fetch_one(&mut *connection)
                .await?;
            let fresh = sqlx::query_scalar::<_, i32>(
                "WITH inserted AS (INSERT INTO jobs.job (id, queue, message, visible_at, enqueued_at) VALUES (uuidv7(), 'uploads', '{}', now(), now()) RETURNING attempt) SELECT attempt FROM inserted",
            )
            .fetch_one(&mut *connection)
            .await?;
            assert_eq!((is_current(&mut connection, &declared).await?, objects, kept, fresh), (Some(true), (true, true, origin), (id.clone(), delivery.clone(), 1, "3".to_owned()), 0));
            Schema::default().complete(&mut *connection, &lease(&id, &delivery)).await?;
            Schema::default().complete(&mut *connection, &lease(&id, &delivery)).await?;
            let receipts = sqlx::query_as::<_, (String, String, String)>("SELECT id::text, settled::text, outcome::text FROM jobs.job WHERE settled IS NOT NULL").fetch_all(&mut *connection).await?;
            assert_eq!(receipts, [(id, delivery, "done".to_owned())]);
            Ok(())
        })
        .await
    })
    .await
}
