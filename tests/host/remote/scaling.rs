use core::cell::RefCell;
use core::error::Error;
use core::pin::pin;
use core::time::Duration;

use futures::stream::{self, FuturesUnordered};
use futures::{StreamExt, TryStreamExt};
use itertools::Itertools;
use reqwest::Client;
use serde_json::json;
use tokio::runtime::Runtime;
use tokio::time::interval;
use zirbana::reference::Address;
use zirbana_accounts_tests::Outcome;
use zirbana_declarations::{
    App, Environment, Exposure, MachineReference, Place, Process, ProcessHandle, Rate, RatePeriod, Ready, ResourceKind, ScalingTarget, app, autoscale, collection, external_zone, image, ingress,
    instance, place, postgres, queue, receive, route,
};
use zirbana_deployment::controller::UnmetDemand;
use zirbana_deployment::observation::alerts::AlertListReport;
use zirbana_deployment::observation::cost;
use zirbana_placement::PlacementConflict;

use crate::support::deployment::{Deployment, HOST};
use crate::support::machines::{Machine, copies, private_url};
use crate::support::programs::{idle, kill_on_stop, unrouted};
use crate::support::suppliers::DigitalOcean;
use crate::support::{BUSYBOX, Invocation, WITHIN};

// --- [VALUES] --------------------------------------------------------------------------

const PER_COPY: u32 = 8;
const PATIENCE: Duration = Duration::from_secs(1);
const SERVED_PERCENT: u8 = 99;
const MEMBERS: u16 = 3;

// --- [TYPES] ---------------------------------------------------------------------------

#[derive(Debug)]
struct Visit {
    answer: reqwest::Result<String>,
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
        let client = web.browser(HOST).pool_max_idle_per_host(0).timeout(PATIENCE).build()?;
        Ok(Self { shop, supplier, client, visits: RefCell::default() })
    }

    fn answering(&self) -> Option<usize> {
        const RECENT: usize = 12;
        let visits = self.visits.borrow();
        visits.last_chunk::<RECENT>().map(|recent| recent.iter().filter_map(|visit| visit.answer.as_ref().ok()).unique().count())
    }

    async fn visit(&self) {
        let asking = async { self.client.get(private_url(HOST, "/")).send().await?.error_for_status()?.text().await };
        let answer = asking.await;
        self.visits.borrow_mut().push(Visit { answer, rented: self.supplier.droplets().len() });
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

    async fn served_by(&self, copies: usize) -> Outcome {
        let serving = async || Ok((self.answering(), self.supplier.droplets().len()));
        self.shop.until(WITHIN, serving, |(answering, _)| *answering == Some(copies)).await.map(drop)
    }
}

// --- [OPERATIONS] ----------------------------------------------------------------------

#[track_caller]
fn assert_within_limits(moment: &str, visits: &[Visit]) {
    let failed = visits.iter().filter_map(|visit| visit.answer.as_ref().err()).collect_vec();
    let allowed = visits.len() * usize::from(100 - SERVED_PERCENT) / 100;
    assert!(failed.len() <= allowed, "{moment}, {} of {} visitors got no answer within {PATIENCE:?}, where the shop allows {allowed}: {failed:?}", failed.len(), visits.len());
}

// --- [FIXTURES] ------------------------------------------------------------------------

fn till() -> Process {
    const ONE_AT_A_TIME: &str = r#"mkdir -p /www/cgi-bin
        cat /proc/sys/kernel/random/uuid >/www/copy
        printf '#!/bin/sh\nexec 9>/tmp/till\nflock 9\nsleep 0.05\nprintf "Content-Type: text/plain\\r\\n\\r\\n"\ncat ../copy\n' >/www/cgi-bin/index.cgi
        chmod +x /www/cgi-bin/index.cgi
        exec httpd -f -p 8080 -h /www"#;
    Process::new().entry(["sh", "-c", ONE_AT_A_TIME]).port(8080).cpus(f64::from(2 * DigitalOcean::processors()) / 5.0).keep(kill_on_stop().ready(Ready::tcp(8080)))
}

fn waking(worker: &ProcessHandle) -> Place { place(worker).replicas(autoscale(0, 1, ScalingTarget::queue_age("1s")).stabilization("3s")) }

fn production(shop: &Deployment, sell: &ProcessHandle, post: &App) -> Environment {
    let [web] = &shop.machines;
    let burst = DigitalOcean::pool("burst", MEMBERS).spend(Rate::new(0.2, "USD", RatePeriod::Hour)).stabilization("5s");
    let office = shop.office_of([MachineReference::from(web), (&burst).into()]);
    let scaled = place(sell).replicas(autoscale(1, 8, ScalingTarget::requests(f64::from(PER_COPY))).stabilization("5s"));
    let store = instance(ResourceKind::Postgres, "post").serves(post);
    let places = [scaled, place(&store).on(web), waking(&post.select("stuck")).on(&burst)];
    let routed = shop.production().instances(store).networks(office).zone(external_zone(HOST)).ingress(ingress(web)).routes(route(sell).exposure(Exposure::private()));
    routed.place(places).machine_pools(burst).collection(collection().every("2s"))
}

// --- [TESTS] ---------------------------------------------------------------------------

#[tokio::test]
async fn a_worker_wakes_for_a_job_while_the_docker_of_another_machine_hangs_and_rests_once_none_is_left() -> Outcome {
    let shop = Deployment::on("post", ["edge", "web"]).await?.with_shared_state().await?;
    let [edge, web] = &shop.machines;
    let letters = queue("letters").keep("3d");
    let worker = app("shop", image(BUSYBOX)).resources("db", postgres()).resources("letters", receive(&letters)).processes("post", idle());
    let (beside, store, post) = (unrouted("beside", "beside"), instance(ResourceKind::Postgres, "shop").serves(&worker), worker.select("post"));
    let places = [place(&store).on(web), place(&beside).on(edge), waking(&post)];
    shop.deploy(&shop.backend().apps([&worker, &beside]).environments(shop.production().networks(shop.office()).instances(store).place(places))).await?;
    shop.install_controller(web).await?;
    let runs = async |on: &[&Machine], expected: &[usize]| shop.until(WITHIN, async || copies(on, &post.address()).await, |running| running == expected).await;
    runs(&[edge, web], &[0, 0]).await?;

    let signal_docker = |signal: &str| edge.exec(&["systemctl", "kill", "--kill-whom=main", signal, "docker.service"]);
    signal_docker("--signal=STOP")?;
    let letter = web.query("shop_db", "SELECT jobs.send('letters', '1')").await?;
    let woken = runs(&[web], &[1]).await;
    signal_docker("--signal=CONT")?;
    woken?;
    assert_eq!(copies(&[edge, web], &post.address()).await?, [0, 1], "the machine whose Docker was silent got a copy too");

    shop.engine(&["queue", "cancel", &letters.address()?, "production", "--job", &letter]).text().await?;
    runs(&[edge, web], &[0, 0]).await.map(drop)
}

#[test]
fn a_tenfold_peak_gets_copies_and_the_one_machine_its_limit_on_cost_pays_for_and_both_leave_after_it_although_a_worker_there_never_starts() -> Outcome {
    const SELL: &str = "app:shop/process:sell";
    const USUAL: u32 = 4;
    const PEAK: u32 = 10 * USUAL;
    const GROWTH: [u32; 3] = [USUAL, 12, 20];
    const FITTING: usize = 4;
    let systems = Runtime::new()?;
    let shop = &systems.block_on(async { Deployment::start("peak").await?.with_shared_state().await })?;
    let supplier = &DigitalOcean::new(shop, MEMBERS.into());
    shop.supplied(supplier.clone(), "DIGITALOCEAN_TOKEN", async |_| {
        let [web] = &shop.machines;
        let (letters, sales) = (queue("letters").keep("3d"), app("shop", image(BUSYBOX)).processes("sell", till()));
        let stuck = idle().keep(kill_on_stop().ready(Ready::tcp(9)));
        let post = app("post", image(BUSYBOX)).resources("db", postgres()).resources("letters", receive(&letters)).processes("stuck", stuck);
        shop.deploy(&shop.backend().apps([&sales, &post]).environments(production(shop, &sales.select("sell"), &post))).await?;
        shop.install_controller(web).await?;
        let (visitors, costs) = (Visitors::new(shop, supplier)?, async || shop.answer::<cost::Report>(&["cost", "production"]).await);

        let growing = stream::iter(GROWTH).then(async |per_second: u32| visitors.during(per_second, visitors.served_by(per_second.div_ceil(PER_COPY).try_into()?)).await);
        let growth = growing.try_collect::<Vec<_>>().await?.into_iter().flat_map(|((), visits)| visits).collect_vec();
        assert_within_limits("while the peak grows", &growth);

        let letter = web.query("post_db", "SELECT jobs.send('letters', '1')").await?;
        let lasting = async {
            visitors.served_by(FITTING).await?;
            let alerts = async || shop.answer::<AlertListReport>(&["alert", "list", "production"]).await;
            shop.until(WITHIN, alerts, |report| report.machines.values().flat_map(|history| &history.alerts).any(|occurrence| occurrence.alert.rule == "demand-unmet")).await?;
            Ok::<_, Box<dyn Error>>((copies(&[web], SELL).await?, shop.controllers().await?, costs().await?))
        };
        let ((beside, controllers, paid), peak) = visitors.during(PEAK, lasting).await?;
        assert_within_limits("at the peak", &peak);
        assert_eq!((beside, supplier.droplets().len()), (vec![2], 1), "two of the {FITTING} copies that answer run on the rented machine");
        let price = json!([{ "currency": "USD", "hourly": DigitalOcean::HOURLY, "monthly": DigitalOcean::MONTHLY }]);
        assert_eq!(paid.total, serde_path_to_error::deserialize::<_, Vec<_>>(price)?, "one machine is what the shop pays for at the peak");
        let UnmetDemand { copies: unmet, .. } = controllers.unmet.get(&SELL.parse::<Address>()?).ok_or_else(|| format!("the controller misses no copy: {controllers:?}"))?;
        let spent = PlacementConflict::Spend { pool: "machine-pool:burst".parse()?, members: 1 };
        assert_eq!((unmet.placed, unmet.limits.contains(&spent)), (FITTING, true), "the limit on cost is in the way of the rest: {unmet:?}");
        let wanted = usize::try_from(PEAK.div_ceil(PER_COPY))?;
        assert!((wanted..=wanted + 1).contains(&unmet.desired), "a reading of the peak can have a request more: {unmet:?}");

        let leaving = async {
            shop.engine(&["queue", "cancel", &letters.address()?, "production", "--job", &letter]).text().await?;
            visitors.served_by(1).await?;
            let returning = async || Ok((costs().await?.total, copies(&[web], SELL).await?));
            shop.until(WITHIN, returning, |(paid, running)| paid.is_empty() && *running == [1]).await.map(drop)
        };
        let ((), after) = visitors.during(USUAL, leaving).await?;
        assert_within_limits("after the peak", &after);
        let rented = [growth, peak, after].iter().flatten().map(|visit| visit.rented).chain([supplier.droplets().len()]).dedup().collect_vec();
        assert_eq!(rented, [0, 1, 0], "one machine was rented once, and given back although one of its programs never started");
        Ok(())
    })
}
