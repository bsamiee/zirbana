use core::cell::RefCell;
use core::error::Error;
use core::pin::pin;
use core::time::Duration;
use std::collections::{BTreeMap, BTreeSet};
use std::thread::available_parallelism;

use futures::stream::{self, FuturesUnordered};
use futures::{StreamExt, TryStreamExt};
use itertools::Itertools;
use jiff::Timestamp;
use reqwest::Client;
use serde::Deserialize;
use serde_json::{Value, json};
use tokio::runtime::Runtime;
use tokio::time::{Instant, interval};
use zirbana::names::Name;
use zirbana::reference::Address;
use zirbana_accounts_tests::{Objects, Outcome};
use zirbana_monitoring::alerts::History;
use zirbana_placement::{PlacementConflict, scheduling::Unmet};

use super::lost_machines::copies;
use super::monitoring::telemetry;
use crate::support::checkout::with;
use crate::support::deployment::{Deployment, answering, app, eventually, unrouted};
use crate::support::machines::private_url;
use crate::support::suppliers::DigitalOcean;

// --- [VALUES] --------------------------------------------------------------------------

const SELL: &str = "app:shop/process:sell";

const POST: &str = "app:shop/process:post";

const USUAL: u32 = 4;

const PEAK: u32 = 10 * USUAL;

const HOST: &str = "example.org";

const PER_COPY: u32 = 8;

const PATIENCE: Duration = Duration::from_secs(1);

const SERVED_PERCENT: u8 = 99;

pub(super) const REGION: &str = "fra1";

pub(super) const SIZE: &str = "s-8vcpu-16gb";

const PRICE: f64 = 0.142_86;

const MONTHLY: f64 = 96.0;

const SPEND: f64 = 0.2;

const MEMBERS: u16 = 3;

// --- [TYPES] ---------------------------------------------------------------------------

// --- [REPORTS]

#[derive(Debug, Deserialize)]
struct Controllers {
    unmet: BTreeMap<Address, Shortage>,
}

#[derive(Debug, Deserialize)]
struct Shortage {
    copies: Unmet,
}

#[derive(Debug, Deserialize)]
struct Costs {
    total: Vec<Value>,
}

#[derive(Debug, Deserialize)]
struct Alerts {
    machines: Vec<(Name, History)>,
}

#[derive(Debug, Deserialize)]
struct Judged {
    measured: Measured,
}

#[derive(Debug, Deserialize)]
struct Measured {
    available: u64,
}

// --- [VISITORS]

#[derive(Debug)]
struct Visit {
    answer: reqwest::Result<String>,
    took: Duration,
    rented: usize,
}

struct Visitors<'shop> {
    shop: &'shop Deployment,
    supplier: &'shop DigitalOcean,
    client: Client,
    visits: RefCell<Vec<Visit>>,
}

impl<'shop> Visitors<'shop> {
    fn new(shop: &'shop Deployment, supplier: &'shop DigitalOcean) -> reqwest::Result<Self> {
        let [web] = &shop.machines;
        let client = web.browser(HOST).pool_max_idle_per_host(0).timeout(5 * PATIENCE).build()?;
        Ok(Self { shop, supplier, client, visits: RefCell::default() })
    }

    async fn visit(&self) {
        let started = Instant::now();
        let asking = async { self.client.get(private_url(HOST, "/")).send().await?.error_for_status()?.text().await };
        let answer = asking.await;
        self.visits.borrow_mut().push(Visit { answer, took: started.elapsed(), rented: self.supplier.droplets().len() });
    }

    async fn during<T>(&self, per_second: u32, work: impl Future<Output = Outcome<T>>) -> Outcome<(T, Vec<Visit>)> {
        let (mut arrivals, mut visiting, mut work) = (interval(Duration::from_secs(1) / per_second), FuturesUnordered::new(), pin!(work));
        let done = loop {
            tokio::select! {
                done = &mut work => break done,
                _ = arrivals.tick() => visiting.push(self.visit()),
                Some(()) = visiting.next() => (),
            }
        };
        visiting.collect::<()>().await;
        Ok((done?, self.visits.take()))
    }

    fn answering(&self) -> Option<usize> {
        const RECENT: usize = 12;
        let visits = self.visits.borrow();
        visits.last_chunk::<RECENT>().map(|recent| recent.iter().filter_map(|visit| visit.answer.as_ref().ok()).unique().count())
    }

    async fn served_by(&self, copies: usize) -> Outcome {
        let serving = async || {
            let (answering, rented) = (self.answering(), self.supplier.droplets().len());
            Ok((answering == Some(copies)).ok_or_else(|| format!("{answering:?} copies answer the visitors in place of {copies}, with {rented} machines rented"))?)
        };
        eventually(serving).await.map_err(|error| format!("{error}\n{}", self.shop.controller_journals()).into())
    }
}

// --- [OPERATIONS] ----------------------------------------------------------------------

fn per_hour(amount: f64) -> Value { json!({ "amount": amount, "currency": "USD", "per": "hour" }) }

fn processors() -> u16 { available_parallelism().ok().and_then(|count| count.get().try_into().ok()).unwrap_or(1) }

async fn raised(shop: &Deployment) -> Outcome<BTreeSet<String>> {
    let alerts: Alerts = shop.answer(&["alert", "list", "production"]).await?;
    Ok(alerts.machines.into_iter().flat_map(|(_, history)| history.alerts).map(|occurrence| occurrence.alert.rule).collect())
}

fn judged(shop: &Deployment) -> Outcome<Judged> {
    let (target, now) = ((f64::from(SERVED_PERCENT) / 100.0).to_string(), Timestamp::now().to_string());
    let probe = ["shop", "--name", "shop", "--location", "web", "--namespace", shop.backend.as_ref(), "--environment", "production"];
    let printed = telemetry(shop, "slo", &[probe.as_slice(), &["--every", "2s", "--window", "1m", "--target", &target, "--until", &now]].concat())?;
    Ok(zirbana::decoding::read(printed.as_bytes())?)
}

#[track_caller]
fn assert_within_limits(moment: &str, visits: &[Visit]) {
    let failed = visits.iter().filter_map(|visit| visit.answer.as_ref().err()).collect_vec();
    let late = visits.iter().filter(|visit| visit.answer.is_ok() && visit.took > PATIENCE).map(|visit| visit.took).collect_vec();
    let allowed = visits.len() * usize::from(100 - SERVED_PERCENT) / 100;
    assert!(
        failed.len() + late.len() <= allowed,
        "{moment}, {} of {} visitors got no answer and {} waited longer than {PATIENCE:?}, where the shop allows {allowed}: {failed:?}, {late:?}",
        failed.len(),
        visits.len(),
        late.len()
    );
}

// --- [FIXTURES] ------------------------------------------------------------------------

pub(super) fn price_list(account: &mut Objects) {
    let hardware = json!({ "vcpus": processors(), "memory": 16_384 });
    account.publish("droplets", &hardware);
    account.stock("sizes", &format!("sizes/{SIZE}"), &with(hardware, &json!({ "slug": SIZE, "available": true, "regions": [REGION], "disk": 320, "price_hourly": PRICE, "price_monthly": MONTHLY })));
}

fn till() -> Value {
    const ONE_AT_A_TIME: &str = r#"mkdir -p /www/cgi-bin
        cat /proc/sys/kernel/random/uuid >/www/copy
        printf '#!/bin/sh\nexec 9>/tmp/till\nflock 9\nsleep 0.05\nprintf "Content-Type: text/plain\\r\\n\\r\\n"\ncat ../copy\n' >/www/cgi-bin/index.cgi
        chmod +x /www/cgi-bin/index.cgi
        exec httpd -f -p 8080 -h /www"#;
    with(answering("sold"), &json!({ "entry": ["sh", "-c", ONE_AT_A_TIME], "cpus": f64::from(2 * processors()) / 5.0 }))
}

fn environment(shop: &Deployment) -> Value {
    let subnet = shop.network.subnet().to_string();
    json!({
        "networks": [{ "id": "network:office", "blocks": [subnet], "subnets": [{ "cidr": subnet, "machines": ["machine:web", "machine-pool:burst"] }] }],
        "zone": { "externalZone": { "id": "zone:example.org" } },
        "ingress": { "entrances": ["machine:web"] },
        "routes": [{ "target": SELL, "visibility": "private" }],
        "place": [{ "workload": SELL, "replicas": { "autoscale": { "min": 1, "max": 8, "targets": [{ "requests": PER_COPY }], "stabilization": "5s" } } }],
        "machinePools": [{
            "id": "machine-pool:burst",
            "capacity": { "digitalocean.droplet": { "region": REGION, "size": SIZE, "launch": { "image": "debian-13-x64" } } },
            "max": MEMBERS,
            "spend": per_hour(SPEND),
            "stabilization": "5s",
            "connection": { "user": "deploy" }
        }],
        "collection": { "every": "2s" },
        "objectives": [{
            "name": "shop",
            "of": { "requests": { "to": SELL, "within": format!("{}s", PATIENCE.as_secs()) } },
            "target": f64::from(SERVED_PERCENT) / 100.0,
            "window": "1m",
            "alerts": [{ "name": "page", "budget": 1, "short": "10s", "long": "1m" }]
        }]
    })
}

// --- [TESTS] ---------------------------------------------------------------------------

#[tokio::test]
async fn a_worker_wakes_for_a_job_that_waits_and_rests_once_none_is_left() -> Outcome {
    const LETTERS: &str = "queue:letters";
    let shop = Deployment::on("post", ["web"]).await?.with_shared_state().await?;
    let [web] = &shop.machines;
    let resources = json!({ "db": { "postgres": {} }, "letters": { "receive": { "queue": { "name": "letters", "keep": "3d" } } } });
    let range = json!({ "autoscale": { "min": 0, "max": 2, "targets": [{ "queueAge": "1s" }], "stabilization": "3s" } });
    shop.define(&json!([app("shop", &resources, &json!({ "post": unrouted("post") }))]), &json!({ "place": [{ "workload": POST, "replicas": range }] }))?;
    shop.converge().await?;
    shop.install_controller(web).await?;
    let is_run_by = async |count: usize| {
        let running = async || {
            let running = copies(&[web], POST).await?;
            Ok((running == [count]).ok_or_else(|| format!("{running:?} copies run in place of {count}"))?)
        };
        eventually(running).await.map_err(|error| Box::<dyn Error>::from(format!("{error}\n{}", shop.controller_journals())))
    };
    is_run_by(0).await?;

    let letter = web.query("shop_db", "SELECT jobs.send('letters', '1')").await?;
    is_run_by(1).await?;
    let cancelled: Value = shop.answer(&["queue", "cancel", LETTERS, "production", "--job", letter.trim()]).await?;
    is_run_by(0).await.map_err(|error| format!("after {cancelled}: {error}"))?;
    Ok(())
}

#[test]
fn a_tenfold_peak_gets_copies_and_the_one_machine_its_limit_on_cost_pays_for_and_both_leave_after_it() -> Outcome {
    const GROWTH: [u32; 3] = [USUAL, 12, 20];
    const FITTING: usize = 4;
    let systems = Runtime::new()?;
    let mut shop = systems.block_on(async { Deployment::on("peak", ["web"]).await?.with_shared_state().await })?;
    let key = shop.credentials.get("ZIRBANA_MACHINE_WEB_KEY").cloned().ok_or("the machine has no login")?;
    shop.credentials.extend((1..=MEMBERS).map(|member| (format!("ZIRBANA_MACHINE_BURST_{member}_KEY"), key.clone())));
    let (shop, supplier) = (&shop, &DigitalOcean::new(&shop, MEMBERS.into(), price_list));
    shop.supplied(supplier.clone(), "DIGITALOCEAN_TOKEN", async || {
        let [web] = &shop.machines;
        shop.define(&json!([app("shop", &json!({}), &json!({ "sell": till() }))]), &environment(shop))?;
        shop.converge().await?;
        shop.install_controller(web).await?;
        let (visitors, costs) = (Visitors::new(shop, supplier)?, async || shop.answer::<Costs>(&["cost", "production"]).await);

        let growing = stream::iter(GROWTH).then(async |per_second: u32| visitors.during(per_second, visitors.served_by(per_second.div_ceil(PER_COPY).try_into()?)).await);
        let growth = growing.try_collect::<Vec<_>>().await?.into_iter().flat_map(|((), visits)| visits).collect_vec();
        assert_within_limits("while the peak grows", &growth);

        let lasting = async {
            visitors.served_by(FITTING).await?;
            eventually(async || Ok(raised(shop).await?.contains("demand-unmet").ok_or("no alert says that copies are missing at the peak")?)).await?;
            Ok::<_, Box<dyn Error>>((copies(&[web], SELL).await?, shop.answer::<Controllers>(&["controller", "status", "production"]).await?, costs().await?))
        };
        let ((beside, controllers, paid), peak) = visitors.during(PEAK, lasting).await?;
        assert_within_limits("at the peak", &peak);
        let judged = judged(shop)?;
        assert!(judged.measured.available >= PEAK.into(), "the monitor judges the visitors of the peak: {judged:?}");
        assert_eq!((beside, supplier.droplets().len()), (vec![2], 1), "two of the {FITTING} copies that answer run on the rented machine");
        assert_eq!(paid.total, [with(per_hour(PRICE), &json!({ "monthly": MONTHLY }))], "one machine is what the shop pays for at the peak");
        let Shortage { copies: unmet } = controllers.unmet.get(&SELL.parse::<Address>()?).ok_or_else(|| format!("the controller misses no copy: {controllers:?}"))?;
        let spent = PlacementConflict::Spend { pool: "machine-pool:burst".parse()?, members: 1 };
        assert_eq!((unmet.placed, unmet.limits.contains(&spent)), (FITTING, true), "the limit on cost is in the way of the rest: {unmet:?}");
        let wanted = usize::try_from(PEAK.div_ceil(PER_COPY))?;
        assert!((wanted..=wanted + 1).contains(&unmet.desired), "a reading of the peak can have a request more: {unmet:?}");

        let leaving = async {
            visitors.served_by(1).await?;
            let returned = async || {
                let (paid, running) = (costs().await?, copies(&[web], SELL).await?);
                Ok((paid.total.is_empty() && running == [1]).ok_or_else(|| format!("after the peak {running:?} copies run beside what the shop still pays: {paid:?}"))?)
            };
            eventually(returned).await
        };
        let ((), after) = visitors.during(USUAL, leaving).await?;
        assert_within_limits("after the peak", &after);
        let rented = [growth, peak, after].iter().flatten().map(|visit| visit.rented).chain([supplier.droplets().len()]).dedup().collect_vec();
        assert_eq!(rented, [0, 1, 0], "one machine was rented once and given back");
        let raised = raised(shop).await?;
        assert!(!raised.contains("page"), "the objective of the shop held all along: {raised:?}");
        Ok(())
    })
}
