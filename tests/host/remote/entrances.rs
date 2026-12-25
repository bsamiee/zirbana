use core::error::Error;
use core::time::Duration;
use std::collections::BTreeMap;
use std::io;
use std::process::{Output, Stdio};

use futures::future::join;
use jiff::Timestamp;
use rustix::process::{Pid, Signal, kill_process};
use serde_json::{Value, json};
use tokio::process::{Child, Command};
use tokio::time::{sleep, timeout};
use zirbana::literal;
use zirbana::reference::Address;
use zirbana_accounts_tests::{Outcome, Shelf};
use zirbana_state::{Holder, Scope, StateFailure};

use super::reach::{interruptions, supplied, texts};
use crate::support::Report;
use crate::support::machine::{Machine, WITHIN, answering, app, internet, with};
use crate::support::names::{Names, is_proxied, text};

// --- [VALUES] --------------------------------------------------------------------------

const TUNNELS: &str = "/client/v4/accounts/023e105f4ecef8ad9ca31a8372d0c353/cfd_tunnel";
const HOST: &str = "example.test";
const ROUTE: &str = "route:example.test";

// --- [TYPES] ---------------------------------------------------------------------------

struct Entrances<'run> {
    names: &'run Names,
    machine: &'run Machine,
}

impl Entrances<'_> {
    async fn leads_to_a_tunnel(&self) -> bool { self.names.records().await.iter().any(|record| text(record, "name") == HOST && is_proxied(record)) }

    async fn tunnelled(&self) -> Option<String> {
        let tunnel = self.names.held(TUNNELS).await.pointer("/0/id")?.as_str()?.to_owned();
        let held = self.names.held(&format!("{TUNNELS}/{tunnel}/configurations")).await;
        let rule = held.pointer("/config/ingress")?.as_array()?.iter().find(|rule| text(rule, "hostname") == HOST)?;
        rule.get("service")?.as_str().map(str::to_owned)
    }

    async fn serving(&self) -> [Option<String>; 2] {
        let through = async |service: &str| self.machine.visited(HOST, service).await.ok();
        let tunnelled = match self.tunnelled().await {
            Some(service) => through(&service).await,
            None => None,
        };
        [tunnelled, through(&format!("http://{}:80", self.machine.private)).await]
    }

    fn engine(&self, arguments: &[&str]) -> Result<Command, Box<dyn Error>> { self.names.entered(self.machine.engine(arguments).envs(internet())) }

    fn applying(&self) -> Result<Child, Box<dyn Error>> { Ok(self.engine(&["apply", "production"])?.stdout(Stdio::null()).stderr(Stdio::null()).spawn()?) }

    async fn applied(&self) -> Result<(), Box<dyn Error>> { Report::read(&timeout(WITHIN, self.engine(&["apply", "--json", "production"])?.output()).await??)?.whole() }

    async fn answered(&self, arguments: &[&str]) -> Result<Value, Box<dyn Error>> {
        let Output { stdout, stderr, .. } = timeout(WITHIN, self.engine(arguments)?.output()).await??;
        Ok(zirbana::decoding::read(&stdout).map_err(|error| format!("{error}: {}", String::from_utf8_lossy(&stderr)))?)
    }

    async fn planned(&self) -> Result<Value, Box<dyn Error>> { self.answered(&["plan", "--json", "production"]).await }

    async fn unlocked(&self) -> Result<(), Box<dyn Error>> {
        while self.answered(&["state", "unlock", "--json", "production"]).await?.pointer("/removed").and_then(Value::as_array).is_none_or(Vec::is_empty) {
            sleep(Duration::from_millis(250)).await;
        }
        Ok(())
    }
}

// --- [OPERATIONS] ----------------------------------------------------------------------

fn define(machine: &Machine, edge: &Value) -> io::Result<()> {
    let process = "app:web/process:serve";
    let entrances = json!({
        "zone": { "cloudflare.zone": { "id": format!("zone:{HOST}") } },
        "ingress": { "machine": "machine:web", "addresses": ["203.0.113.7"], "ttl": 30 },
        "routes": [with(json!({ "target": process }), edge), { "target": process, "subdomain": "beside" }]
    });
    machine.define(&Value::from(vec![app("web", &json!({}), &json!({ "serve": answering("page") }))]), &with(machine.routed(process), &entrances))
}

async fn expires(machine: &Machine) -> Result<Option<Timestamp>, Box<dyn Error>> {
    let state = machine.state().await?;
    let cached = state.record(&ROUTE.parse()?).and_then(|record| record.outputs()?.values.get("published")?.pointer("/publication/cached")?.as_array());
    let until = cached.into_iter().flatten().map(|held| text(held, "until").parse::<Timestamp>()).collect::<Result<Vec<_>, _>>()?;
    Ok(until.into_iter().max().filter(|last| *last > Timestamp::now()))
}

async fn expire(machine: &Machine, until: Timestamp) -> Result<(), Box<dyn Error>> {
    let [user, host, program, command] = ["1000", "laptop", "zirbana", "apply"].map(str::to_owned);
    let claim = machine.store().open(&literal!(Name, "production"), Scope::everything(), &Holder { user, host, program, command, started: Timestamp::now() }).await?;
    let route = ROUTE.parse::<Address>()?;
    let changing = claim.update(|state| {
        let outputs = state.records.get_mut(&route).and_then(|record| record.standing.as_mut()?.outcome.as_mut()?.as_mut().ok());
        let cached = outputs.and_then(|held| held.values.get_mut("published")?.pointer_mut("/publication/cached")?.as_array_mut());
        cached.into_iter().flatten().filter_map(Value::as_object_mut).for_each(|held| drop(held.insert("until".to_owned(), json!(until))));
        Ok::<_, StateFailure>(())
    });
    let changed = changing.await;
    claim.release().await?;
    Ok(changed?)
}

async fn switched(entrances: &Entrances<'_>, edge: &Value, is_tunnelled: bool) -> Result<(), Box<dyn Error>> {
    let page = || Some("page".to_owned());
    define(entrances.machine, edge)?;
    let plan = entrances.planned().await?;
    let mut stopped = entrances.applying()?;
    let answered_anew = async {
        while entrances.leads_to_a_tunnel().await != is_tunnelled {
            sleep(Duration::from_millis(100)).await;
        }
    };
    timeout(WITHIN, answered_anew).await?;
    kill_process(stopped.id().and_then(|id| Pid::from_raw(id.cast_signed())).ok_or("the apply ended before the record changed")?, Signal::INT)?;
    timeout(WITHIN, stopped.wait()).await??;
    assert_eq!(entrances.serving().await, [page(), page()], "the apply stopped once the record had changed, and it leads to a tunnel: {is_tunnelled}");

    let mut cut = entrances.applying()?;
    for _ in 0..20 {
        assert_eq!(entrances.serving().await, [page(), page()], "resolvers hold both answers, and the record leads to a tunnel: {is_tunnelled}");
        sleep(Duration::from_millis(250)).await;
    }
    let announced = interruptions(&plan);
    assert!(announced.contains_key(ROUTE) && announced.values().all(|interruption| *interruption == "none"), "nobody noticed the change: {plan}");
    let recorded = async {
        while expires(entrances.machine).await?.is_none() {
            sleep(Duration::from_millis(250)).await;
        }
        Ok::<_, Box<dyn Error>>(())
    };
    timeout(WITHIN, recorded).await??;
    cut.kill().await?;

    let until = Timestamp::now() + Duration::from_secs(20);
    expire(entrances.machine, until).await?;
    let mut superseded = entrances.applying()?;
    let visited = async {
        while Timestamp::now() + Duration::from_secs(2) < until {
            assert_eq!(entrances.serving().await, [page(), page()], "the next apply waits for the rest of the time");
            sleep(Duration::from_millis(250)).await;
        }
    };
    let unlocking = async {
        sleep(Duration::from_secs(10)).await;
        timeout(WITHIN, entrances.unlocked()).await?
    };
    let (unlocked, ()) = join(unlocking, visited).await;
    unlocked?;
    let ended = timeout(WITHIN, superseded.wait()).await??;
    assert_eq!((ended.success(), entrances.serving().await), (false, [page(), page()]), "an apply that lost its claim while it waited closes no entrance");
    entrances.applied().await?;
    assert_eq!(entrances.serving().await, if is_tunnelled { [page(), None] } else { [None, page()] }, "the former entrance is closed");
    let settled = entrances.planned().await?;
    assert_eq!(interruptions(&settled), BTreeMap::new(), "nothing is left to change: {settled}");
    Ok(())
}

// --- [TESTS] ---------------------------------------------------------------------------

#[test]
fn a_covered_name_that_changes_its_entrance_is_served_at_both_until_the_former_answer_has_expired() -> Outcome {
    let shelf = Shelf::cloudflare(|objects| {
        objects.stock("zones", "zones/shop", &json!({ "id": "shop", "name": HOST, "name_servers": ["ns.test"] }));
        objects.stock("certificate_packs", "zones/shop/ssl/certificate_packs", &json!([{ "hosts": [HOST, "*.example.test"] }]));
    });
    let names = Names::new(HOST, shelf)?;
    let cloud = names.clone();
    supplied(
        "entrances",
        |_| cloud,
        "CLOUDFLARE_API_TOKEN",
        async |machine| {
            let entrances = Entrances { names: &names, machine };
            names.start(&machine.docker).await?;
            define(machine, &json!({ "subdomain": "v1.api", "edge": { "cloudflare.tunnel": {} } }))?;
            let failures = texts(&entrances.planned().await?, "failures");
            let refusals = failures.iter().map(|failure| ["v1.api.example.test", "*.example.test"].map(|name| failure.contains(name))).collect::<Vec<_>>();
            assert_eq!(refusals, [[true; 2]], "a tunnel hostname that no certificate of its zone covers is refused: {failures:?}");
            define(machine, &json!({}))?;
            entrances.applied().await?;
            assert_eq!(entrances.serving().await, [None, Some("page".to_owned())], "a direct route has one entrance");
            Box::pin(switched(&entrances, &json!({ "edge": { "cloudflare.tunnel": {} } }), true)).await?;
            Box::pin(switched(&entrances, &json!({}), false)).await
        },
    )
}
