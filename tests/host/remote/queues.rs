use core::iter;
use core::num::NonZero;
use std::collections::{BTreeMap, BTreeSet};
use std::io;

use itertools::Itertools;
use serde::Deserialize;
use serde_json::{Value, json};
use sqlx::postgres::{PgConnectOptions, PgPoolOptions};
use sqlx::{Connection, PgConnection};
use uuid::Uuid;
use zirbana::daemon::HostDuty;
use zirbana::reference::{Address, Segment};
use zirbana_accounts_tests::Outcome;
use zirbana_deployment::machines::daemons::service_prefix;
use zirbana_docker_tests::Outage;
use zirbana_jobs::postgres::schema::Schema;
use zirbana_jobs::{Delivery, Postgres, Worker, WorkerConfig};
use zirbana_jobs_tests::work;
use zirbana_placement::catalog::Generated;
use zirbana_postgres::installation::PORT;
use zirbana_postgres_tests::options;
use zirbana_reachability::paths::Encryption;

use crate::support::deployment::{Deployment, app, eventually, unrouted};
use crate::support::machines::Machine;
use crate::support::services::credential;

// --- [VALUES] --------------------------------------------------------------------------

const SHOP: &str = "shop_db";
const MAIL: &str = "mail_db";
const RECEIPTS: &str = "receipts";

const EXPIRE: &str = "
UPDATE jobs.outbox SET acknowledged_at = acknowledged_at - interval '30 days';
UPDATE jobs.job SET finished_at = finished_at - interval '30 days';
SELECT jobs.delete_expired(ARRAY(SELECT name FROM jobs.queue), 1000);
";

// --- [TYPES] ---------------------------------------------------------------------------

#[derive(Debug, Deserialize)]
struct RelayPath {
    caller: Address,
    server: Address,
    from: Address,
    to: Option<Address>,
    encryption: Encryption,
}

// --- [OPERATIONS] ----------------------------------------------------------------------

// --- [DEFINITIONS]

fn define(backend: &Deployment<2>, is_declared: bool) -> io::Result<()> {
    let queue = || json!({ "queue": { "name": RECEIPTS, "keep": "3d" } });
    let resources = |key: &str, request: Value| {
        let queued = is_declared.then(|| (key.to_owned(), request));
        iter::once(("db".to_owned(), json!({ "postgres": {} }))).chain(queued).collect::<Value>()
    };
    let apps =
        [app("shop", &resources("receipts", queue()), &json!({ "serve": unrouted("shop") })), app("mail", &resources("inbox", json!({ "receive": queue() })), &json!({ "serve": unrouted("mail") }))];
    let instances = ["shop", "mail"].map(|name| json!({ "id": format!("instance:{name}"), "service": "postgres", "serves": [format!("app:{name}")] }));
    let environment = json!({
        "networks": backend.networks(),
        "instances": instances,
        "place": [
            { "workload": "instance:shop", "on": "machine:counter" },
            { "workload": "app:shop", "on": "machine:counter" },
            { "workload": "instance:mail", "on": "machine:office" },
            { "workload": "app:mail", "on": "machine:office" }
        ]
    });
    backend.define(&json!(apps), &environment)
}

// --- [ORDERS]

async fn order(counter: &Machine, number: u32, [delay, age]: [&str; 2], ending: &str) -> Outcome {
    let taken = format!(
        "BEGIN; INSERT INTO orders VALUES ({number}) ON CONFLICT DO NOTHING;
         SELECT jobs.send('{RECEIPTS}', '{number}', key => 'order-{number}', delay => '{delay}');
         UPDATE jobs.outbox SET sent_at = sent_at - interval '{age}' WHERE sent_at >= now(); {ending};"
    );
    counter.query(SHOP, &taken).await.map(drop)
}

async fn holds(machine: &Machine, database: &str, condition: &str) -> Outcome {
    let answer = machine.query(database, &format!("SELECT {condition}")).await?;
    Ok((answer.trim() == "t").ok_or_else(|| format!("{database} on {}: {condition} is not so", machine.name()))?)
}

async fn arrived(counter: &Machine) -> Outcome { eventually(async || holds(counter, SHOP, "NOT EXISTS (SELECT FROM jobs.outbox WHERE acknowledged_at IS NULL)").await).await }

// --- [MAIL]

async fn login(backend: &Deployment<2>, office: &Machine) -> Outcome<PgConnectOptions> {
    let state = backend.state().await?;
    let held = state.services.instances.values().find(|server| server.shares.contains_key(MAIL)).ok_or("no server is recorded for mail")?;
    Ok(options(office.reach(PORT).await?, MAIL, credential(held, MAIL, Generated::Password)?, MAIL))
}

async fn mailer(backend: &Deployment<2>, office: &Machine) -> Outcome<Worker> {
    let pool = PgPoolOptions::new().max_connections(2).connect_lazy_with(login(backend, office).await?);
    Ok(Postgres::new(pool, Schema::default()).queue(RECEIPTS.to_owned(), WorkerConfig::default()))
}

async fn taken(backend: &Deployment<2>, worker: &Worker, step: &str) -> Outcome<Delivery<'static>> {
    const HELD: &str = "SELECT jsonb_pretty(jsonb_build_object('now', jobs.now(), 'queues', (SELECT jsonb_agg(q) FROM jobs.queue q), 'jobs', (SELECT jsonb_agg(j) FROM jobs.job j),
        'workers', (SELECT jsonb_agg(w) FROM jobs.worker w), 'sessions', (SELECT jsonb_agg(to_jsonb(a)) FROM pg_stat_activity a WHERE a.datname = current_database())))";
    let [_, office] = &backend.machines;
    match work(worker).await {
        Ok(delivery) => Ok(delivery),
        Err(failure) => {
            let entered = PgConnection::connect_with(&login(backend, office).await?).await.map(drop);
            let held = office.query(MAIL, HELD).await;
            Err(format!("{step}: {failure}\na login of mail: {entered:?}\nthe store of mail: {}\n{}", held.unwrap_or_else(|error| error.to_string()), backend.journals("")).into())
        }
    }
}

async fn mailed(backend: &Deployment<2>, worker: &Worker, step: &str, count: usize) -> Outcome<Vec<(Uuid, u32)>> {
    let mut receipts = Vec::new();
    while receipts.len() < count {
        let delivery = taken(backend, worker, step).await?;
        receipts.push((delivery.envelope().lease.id, delivery.envelope().decode()?));
        delivery.complete(zirbana_jobs::Outcome::Completed).await?;
    }
    Ok(receipts)
}

// --- [RELAYS]

async fn relay_paths(backend: &Deployment<2>) -> Outcome<Vec<RelayPath>> {
    let plan = backend.plan().await?;
    let paths = plan.get("paths").map(serde_path_to_error::deserialize::<_, Vec<RelayPath>>).transpose()?;
    Ok(paths.into_iter().flatten().filter(|path| matches!(path.caller.segments(), [Segment::Machine(_), Segment::Daemon(_)])).collect())
}

async fn delivering(counter: &Machine) -> Outcome<String> {
    let session = "SELECT pid FROM pg_locks WHERE locktype = 'advisory' AND granted AND objsubid = 1
        AND (classid::bigint << 32) | objid::bigint IN (SELECT jobs.relay_lock(destination) FROM jobs.queue)";
    let session = counter.query(SHOP, session).await?;
    Ok(Some(session.trim().to_owned()).filter(|session| !session.is_empty()).ok_or("no relay delivers to mail")?)
}

async fn lost(counter: &Machine, session: &str) -> Outcome { eventually(async || holds(counter, SHOP, &format!("NOT EXISTS (SELECT FROM pg_stat_activity WHERE pid = {session})")).await).await }

fn has_relay(backend: &Deployment<2>, machine: &Machine) -> io::Result<bool> {
    let unit = format!("{}{}.service", service_prefix(&backend.project), HostDuty::OutboxRelay);
    Ok(machine.exec(&["systemctl", "show", "--property=LoadState", "--value", &unit])?.trim() == "loaded")
}

async fn open_ports(backend: &Deployment<2>, counter: &Machine, office: &Machine) -> Outcome<BTreeSet<NonZero<u16>>> {
    const DIAL: &str = r#"address=$1 && shift && for port; do timeout 2 bash -c "</dev/tcp/$address/$port" 2>/dev/null && echo "$port"; done; true"#;
    let state = backend.state().await?;
    let held = state.services.instances.values().find(|server| server.shares.contains_key(MAIL)).ok_or("no server is recorded for mail")?;
    let ports = held.members.values().flat_map(|member| member.ports.values()).map(ToString::to_string).collect_vec();
    let address = office.address().to_string();
    let open = counter.exec(&["bash", "-c", DIAL, "bash", address.as_str()].into_iter().chain(ports.iter().map(String::as_str)).collect_vec())?;
    Ok(open.lines().map(str::parse).collect::<Result<_, _>>()?)
}

// --- [TESTS] ---------------------------------------------------------------------------

#[tokio::test]
async fn every_order_taken_while_mail_stood_apart_for_an_hour_reaches_it_and_gets_one_receipt() -> Outcome {
    const STALL: &str = "
        CREATE FUNCTION stall() RETURNS trigger LANGUAGE plpgsql AS $$ BEGIN PERFORM pg_sleep(20); RETURN NULL; END $$;
        CREATE TRIGGER stall AFTER INSERT ON jobs.job FOR EACH ROW EXECUTE FUNCTION stall();
    ";
    const STALLED: &str = "EXISTS (SELECT FROM pg_stat_activity WHERE wait_event = 'PgSleep')";
    const NOW: [&str; 2] = ["0 min"; 2];
    const AN_HOUR_AGO: [&str; 2] = ["50 min", "1 hour"];
    let backend = Deployment::on("orders", ["counter", "office"]).await?;
    let [counter, office] = &backend.machines;
    define(&backend, true)?;
    backend.converge().await?;
    let paths = relay_paths(&backend).await?;
    let ways = paths.iter().map(|path| [&path.from, &path.server].map(ToString::to_string)).collect::<Vec<_>>();
    assert_eq!(ways, [["machine:counter", "instance:mail"]], "servers that a relay reaches on another machine: {paths:?}");
    assert!(paths.iter().all(|path| path.encryption == Encryption::Tls && path.to.as_ref().is_some_and(|to| to.to_string() == "machine:office")), "{paths:?}");
    counter.query(SHOP, "CREATE TABLE orders (number int PRIMARY KEY)").await?;

    order(counter, 1, NOW, "COMMIT").await?;
    arrived(counter).await?;
    let mailer = mailer(&backend, office).await?;
    let interrupted = taken(&backend, &mailer, "the first order").await?;
    let first = (interrupted.envelope().lease.id, interrupted.envelope().decode::<u32>()?);
    drop(interrupted);
    let mut receipts = mailed(&backend, &mailer, "the order whose attempt broke off", 1).await?;
    assert_eq!(receipts, [first], "the first receipt goes out under the ID of the attempt that broke off");

    let connected = delivering(counter).await?;
    let apart = office.interrupt(Outage::Partition(vec![counter.address().into()])).await?;
    for number in 2..=9 {
        order(counter, number, AN_HOUR_AGO, "COMMIT").await?;
    }
    order(counter, 5, AN_HOUR_AGO, "COMMIT").await?;
    order(counter, 10, AN_HOUR_AGO, "ROLLBACK").await?;
    lost(counter, &connected).await?;
    holds(counter, SHOP, "count(*) = 9 FROM jobs.outbox WHERE acknowledged_at IS NULL").await?;
    holds(office, MAIL, "count(*) = 1 FROM jobs.job").await?;
    apart.end().await?;
    arrived(counter).await?;
    receipts.extend(mailed(&backend, &mailer, "the orders of the hour apart", 8).await?);
    drop(mailer);

    office.query(MAIL, STALL).await?;
    order(counter, 11, NOW, "COMMIT").await?;
    eventually(async || holds(office, MAIL, STALLED).await).await?;
    let session = delivering(counter).await?;
    let frozen = office.interrupt(Outage::Freeze).await?;
    lost(counter, &session).await?;
    frozen.end().await?;
    arrived(counter).await?;
    office.query(MAIL, "DROP TRIGGER stall ON jobs.job; DROP FUNCTION stall").await?;
    receipts.extend(mailed(&backend, &self::mailer(&backend, office).await?, "the order whose delivery lost its answer", 1).await?);

    let sent = receipts.iter().map(|(_, number)| *number).sorted().collect_vec();
    let orders = counter.query(SHOP, "SELECT number FROM orders ORDER BY number").await?.lines().map(str::parse::<u32>).collect::<Result<Vec<_>, _>>()?;
    assert_eq!(sent, orders, "one receipt for each order that was committed, also for the one sent twice and the one whose delivery lost its answer");
    let jobs = office.query(MAIL, "SELECT id, count(*) FROM jobs.job GROUP BY id").await?;
    let expected = receipts.iter().map(|(id, _)| (id.to_string(), "1")).collect::<BTreeMap<_, _>>();
    assert_eq!(jobs.lines().filter_map(|row| row.split_once('|')).map(|(id, count)| (id.to_owned(), count)).collect::<BTreeMap<_, _>>(), expected, "jobs that mail ever got");

    assert_eq!([has_relay(&backend, counter)?, open_ports(&backend, counter, office).await?.is_empty()], [true, false], "the relay beside the shop, and its way to mail");
    counter.query(SHOP, EXPIRE).await?;
    eventually(async || holds(counter, SHOP, "bool_and(pruned_through = receipts_pruned_through) FROM jobs.queue").await).await?;
    office.query(MAIL, EXPIRE).await?;
    define(&backend, false)?;
    backend.converge().await?;
    let left = [has_relay(&backend, counter)?, has_relay(&backend, office)?];
    assert_eq!(
        (left, open_ports(&backend, counter, office).await?, relay_paths(&backend).await?.len()),
        ([false; 2], BTreeSet::new(), 0),
        "relays, open ports of mail and planned ways once the queue is withdrawn"
    );
    Ok(())
}
