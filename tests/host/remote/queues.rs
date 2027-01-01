use core::net::SocketAddr;
use core::time::Duration;

use zirbana::daemon::HostDuty;
use zirbana::reference::{Address, Segment};
use zirbana_accounts_tests::Outcome;
use zirbana_declarations::{App, ResourceKind, app, image, instance, place, postgres, queue, receive};
use zirbana_deployment::host::paths::{EngineHome, Location};
use zirbana_docker_tests::Outage;
use zirbana_jobs_tests::postgres::aged;
use zirbana_reachability::paths::Encryption;

use crate::support::BUSYBOX;
use crate::support::deployment::Deployment;
use crate::support::fixtures::settles;
use crate::support::machines::Machine;
use crate::support::programs::httpd;

// --- [VALUES] --------------------------------------------------------------------------

const SHOP: &str = "shop_db";

// --- [OPERATIONS] ----------------------------------------------------------------------

async fn deploy(backend: &Deployment<2>, running: &[(&str, &App, &Machine)]) -> Outcome {
    let production = running.iter().fold(backend.production().networks(backend.office()), |production, (name, app, machine)| {
        let server = instance(ResourceKind::Postgres, *name).serves(*app);
        production.place([place(&server).on(*machine), place(*app).on(*machine)]).instances(server)
    });
    backend.deploy(&backend.backend().apps(running.iter().map(|(_, app, _)| *app)).environments(production)).await
}

async fn order(counter: &Machine, number: u32, ending: &str) -> Outcome {
    let taken = format!(
        "BEGIN; INSERT INTO orders VALUES ({number}) ON CONFLICT DO NOTHING;
         SELECT jobs.send('receipts', '{number}', key => 'order-{number}', delay => '50 min');
         UPDATE jobs.outbox SET sent_at = sent_at - interval '1 hour' WHERE sent_at >= now(); {ending};"
    );
    counter.query(SHOP, &taken).await.map(drop)
}

// --- [TESTS] ---------------------------------------------------------------------------

#[tokio::test]
async fn every_order_taken_while_mail_stood_apart_for_an_hour_reaches_it_once_over_a_way_that_leaves_with_the_queue_but_not_before_its_last_message() -> Outcome {
    const MAIL: &str = "mail_db";
    const DELIVERED: &str = "NOT EXISTS (SELECT FROM jobs.outbox WHERE acknowledged_at IS NULL)";
    const RELAYING: &str = "SELECT pid FROM pg_locks WHERE locktype = 'advisory' AND granted AND objsubid = 1
        AND (classid::bigint << 32) | objid::bigint IN (SELECT jobs.lock_id('relay', destination) FROM jobs.queue)";
    const DUE: &str = "SELECT message #>> '{}' FROM jobs.job WHERE visible_at <= jobs.now() ORDER BY (message #>> '{}')::int";
    let backend = Deployment::on("orders", ["counter", "office"]).await?;
    let [counter, office] = &backend.machines;
    let [shop, mail] = ["shop", "mail"].map(|name| app(name, image(BUSYBOX)).resources("db", postgres()).processes("web", httpd(name)));
    let (receipts, relay) = (queue("receipts").keep("3d"), backend.unit(HostDuty::OutboxRelay));
    let [sending, receiving] = [shop.clone().resources("receipts", &receipts), mail.clone().resources("inbox", receive(&receipts))];
    let ways = async || -> Outcome<_> {
        let relays = backend.review().await?.paths.into_iter().filter(|path| matches!(path.caller.segments(), [Segment::Machine(_), Segment::Daemon(_)]));
        let planned = relays.map(|path| (path.from, path.server, path.to, path.encryption)).collect::<Vec<_>>();
        let running = [counter, office].try_map(|machine| machine.state_of(&relay, "LoadState").map(|state| state == "loaded"))?;
        let state = backend.state().await?;
        let server = state.services.instances.values().find(|server| server.logins.contains_key(MAIL)).ok_or("no server is recorded for mail")?;
        let is_open = server.members.values().flat_map(|member| member.ports.values()).any(|port| counter.reaches(SocketAddr::from((office.address(), port.get()))));
        Ok((planned, running, is_open))
    };
    let exchanging = [("shop", &sending, counter), ("mail", &receiving, office)];
    deploy(&backend, &exchanging).await?;
    let [from, server, to] = ["machine:counter", "instance:mail", "machine:office"].try_map(str::parse::<Address>)?;
    assert_eq!(
        ways().await?,
        (vec![(from, server, Some(to), Encryption::Tls)], [true; 2], true),
        "one way between both machines, that of the sender, a relay beside each database, as the one of mail ends what its queue has kept for its time, and an open port"
    );
    counter.query(SHOP, "CREATE TABLE orders (number int PRIMARY KEY)").await?;
    order(counter, 1, "COMMIT").await?;
    counter.until(SHOP, DELIVERED).await?;

    let session = counter.query(SHOP, RELAYING).await?;
    let apart = office.interrupt(Outage::Partition(vec![counter.address().into()])).await?;
    for number in (2..=9).chain([5]) {
        order(counter, number, "COMMIT").await?;
    }
    order(counter, 10, "ROLLBACK").await?;
    counter.until(SHOP, &format!("NOT EXISTS (SELECT FROM pg_stat_activity WHERE pid = {session})")).await?;
    counter.holds(SHOP, "count(*) = 9 FROM jobs.outbox WHERE acknowledged_at IS NULL").await?;
    office.holds(MAIL, "count(*) = 1 FROM jobs.job").await?;
    apart.end().await?;
    counter.until(SHOP, DELIVERED).await.map_err(|error| format!("{error}\n{}", backend.journals("")))?;
    let orders = counter.query(SHOP, "SELECT number FROM orders ORDER BY number").await?;
    assert_eq!(office.query(MAIL, DUE).await?, orders, "one receipt is due for each order that was committed, also for the one sent twice");

    let expiring = aged(Duration::from_hours(30 * 24));
    counter.query(SHOP, &expiring).await?;
    counter.until(SHOP, "bool_and(pruned_through = receipts_pruned_through) FROM jobs.queue").await?;
    office.query(MAIL, &format!("SELECT jobs.cancel(queue, id) FROM jobs.job; {expiring}")).await?;
    deploy(&backend, &[("shop", &shop, counter), ("mail", &mail, office)]).await?;
    assert_eq!(ways().await?, (Vec::new(), [false; 2], false), "nothing is left of the way once the queue is withdrawn");

    deploy(&backend, &exchanging).await?;
    counter.exec(&["systemctl", "stop", &relay])?;
    order(counter, 11, "COMMIT").await?;
    let [mounted, engines] = [Location::CurrentEngine, Location::Engines].map(|location| EngineHome::System.path(location).display().to_string());
    counter.exec(&["umount", "--lazy", &mounted])?;
    counter.exec(&["rm", "-r", &engines])?;
    deploy(&backend, &[("mail", &mail, office)]).await?;
    settles(async || office.query(MAIL, DUE).await, "11", "what came of an order whose app left the definition while the machine lacked the engine that has to relay it").await
}
