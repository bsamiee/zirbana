use core::error::Error;
use std::collections::{BTreeMap, BTreeSet};
use std::env;

use serde_json::{Value, json};
use tokio::runtime::Runtime;
use zirbana_accounts::digitalocean::{Client, network_tag};
use zirbana_accounts_tests::{Bytes, Cloud, Outcome, Reply, Request, Shelf, connected, reply};

use crate::support::machine::{Machine, app, unrouted, with};

// --- [VALUES] --------------------------------------------------------------------------

const STORING: &str = "public.ecr.aws/docker/library/registry:3@sha256:b16f50434f3fc0f545c4b340b166b0d80f229c027859729bff1407396d006586";

// --- [TYPES] ---------------------------------------------------------------------------

#[derive(Debug)]
struct Mesh(String);

#[async_trait::async_trait]
impl Cloud for Mesh {
    async fn answer(&self, request: Request<Bytes>) -> Reply {
        let peers = request.uri().path().ends_with("/peers").then(|| json!({ "id": "p1", "name": "web", "ip": self.0, "connected": true, "approval_required": false, "groups": null }));
        reply(http::StatusCode::OK, Value::from_iter(peers).to_string())
    }

    fn is_near(&self) -> bool { false }
}

#[derive(Debug)]
struct Digitalocean(Shelf);

#[async_trait::async_trait]
impl Cloud for Digitalocean {
    async fn answer(&self, request: Request<Bytes>) -> Reply { self.0.answer(request).await }

    async fn reset(&self) -> Outcome { self.0.reset().await }

    fn is_near(&self) -> bool { false }
}

// --- [OPERATIONS] ----------------------------------------------------------------------

pub(super) fn supplied<C: Cloud + 'static>(purpose: &str, cloud: impl FnOnce(&Machine) -> C, credential: &str, run: impl AsyncFnOnce(&Machine) -> Outcome) -> Outcome {
    let beside = Runtime::new()?;
    let machine = beside.block_on(Machine::start(purpose))?;
    let known = fs_err::read(env::var_os("SSL_CERT_FILE").unwrap_or_else(|| "/etc/ssl/certs/ca-certificates.crt".into()))?;
    connected(cloud(&machine), |_, runtime| {
        let both = machine.path("authorities.pem");
        fs_err::write(&both, [known, fs_err::read(env::var_os("SSL_CERT_FILE").ok_or("the internet states its authority")?)?].join(&b'\n'))?;
        let variables = [(credential, Some("token".into())), ("SSL_CERT_FILE", Some(both.into_os_string())), ("NO_PROXY", Some("public.ecr.aws,.cloudfront.net".into()))];
        temp_env::with_vars(variables, || runtime.block_on(run(&machine)))
    })
}

fn answering(word: &str, port: u16) -> Value {
    let script = format!("mkdir /www && printf '{word}' > /www/index.html && exec httpd -f -p {port} -h /www");
    json!({ "entry": ["sh", "-c", script], "port": port, "keep": { "ready": { "http": "/" } } })
}

pub(super) fn texts(plan: &Value, field: &str) -> Vec<String> { plan.get(field).and_then(Value::as_array).into_iter().flatten().filter_map(Value::as_str).map(str::to_owned).collect() }

pub(super) fn interruptions(plan: &Value) -> BTreeMap<&str, &str> {
    let changes = plan.get("changes").and_then(Value::as_array).into_iter().flatten();
    let changes = changes.filter(|change| !matches!(change.get("action").and_then(Value::as_str), Some("check" | "keep")));
    changes.filter_map(|change| Some((change.get("address")?.as_str()?, change.get("interruption")?.as_str()?))).collect()
}

fn stopped_first(events: &[String], former: &str, next: &str) -> bool {
    let at = |action: &str, id: &str| events.iter().position(|event| event.starts_with(&format!("{action} {id}")));
    at("die", former).zip(at("start", next)).is_some_and(|(ended, started)| ended < started)
}

// --- [TESTS] ---------------------------------------------------------------------------

#[tokio::test]
async fn a_plan_says_who_reaches_a_route_and_refuses_one_that_nobody_can() -> Result<(), Box<dyn Error>> {
    let machine = Machine::start("reach").await?;
    let apps = Value::from(vec![app("web", &json!({ "files": { "bucket": { "public": true } } }), &json!({ "serve": answering("first", 8080) }))]);
    let private = machine.routed("app:web/process:serve");
    let everybody = json!({ "routes": [{ "target": "app:web/process:serve" }] });
    let refusal = |plan: &Value| texts(plan, "failures").into_iter().filter(|failure| failure.contains("the route example.org")).count();
    let mut planned = Vec::new();
    for environment in [&private, &with(private.clone(), &json!({ "networks": [] })), &with(private.clone(), &everybody)] {
        machine.define(&apps, environment)?;
        planned.push(machine.plan().await?);
    }
    let [reached, unreached, public] = planned.as_slice() else { return Err("three environments were planned".into()) };
    assert_eq!((reached.pointer("/exposure/private"), refusal(reached)), (Some(&json!([machine.private])), 0), "{reached}");
    assert_eq!((unreached.pointer("/exposure/private"), refusal(unreached)), (Some(&json!([])), 1), "{unreached}");
    let open = public.pointer("/exposure/public").and_then(Value::as_array).ok_or("the plan names the public addresses")?;
    assert!(!open.iter().any(|address| address == &json!(machine.private) || address.as_str().is_some_and(|address| address.starts_with("127."))), "{public}");
    assert_eq!(refusal(public), usize::from(open.is_empty()), "{public}");
    assert_eq!(texts(reached, "notes").iter().filter(|note| note.contains("app:web/bucket:files is public")).count(), 1, "{reached}");
    Ok(())
}

#[test]
fn a_private_route_is_served_over_a_mesh_alone() -> Outcome {
    supplied(
        "mesh",
        |machine| Mesh(machine.private.clone()),
        "NETBIRD_TOKEN",
        async |machine| {
            let environment = with(machine.routed("app:web/process:serve"), &json!({ "networks": [] }));
            machine.define_in(
                &json!({ "netbird.network": { "endpoint": "https://netbird.example/api" } }),
                &Value::from(vec![app("web", &json!({}), &json!({ "serve": answering("a page", 8080) }))]),
                &environment,
            )?;
            let plan = machine.plan().await?;
            assert_eq!(plan.pointer("/exposure/private"), Some(&json!([machine.private])), "{:?} {plan}", texts(&plan, "notes"));
            machine.converge().await?;
            assert_eq!(machine.served("example.org").await?, "a page");
            Ok(())
        },
    )
}

#[test]
fn an_apply_never_closes_ssh_to_the_address_it_logs_in_from() -> Outcome {
    const APART: &str = "198.51.100.0/24";
    supplied(
        "operators",
        |_| Digitalocean(Shelf::digitalocean(|_| ())),
        "DIGITALOCEAN_TOKEN",
        async |machine| {
            machine.exec(&["/usr/sbin/sshd", "-o", &format!("ListenAddress={}:2222", machine.private)])?;
            let supplier = Client::connect("token")?;
            let ordered = supplier.write::<Value>(http::Method::POST, ["droplets"], &json!({ "networks": { "v4": [{ "ip_address": machine.private, "type": "public" }], "v6": [] } })).await?;
            let named = machine.named("machine:web");
            let droplet = json!({
                "existing": ordered.pointer("/droplet/id").ok_or("the supplier names the droplet")?.to_string(),
                "capacity": { "digitalocean.droplet": { "region": "nyc3", "size": "s-1vcpu-1gb" } },
                "connection": with(named.get("connection").cloned().unwrap_or_default(), &json!({ "port": 2222 })),
            });
            let web = with(named, &droplet);
            let define = |word: &str, operators: &str| {
                let subnet = json!({ "cidr": "192.168.40.0/24", "machines": ["machine:web"] });
                let office = json!({ "id": "network:office", "provider": { "digitalocean.vpc": { "region": "nyc3" } }, "blocks": ["192.168.40.0/24"], "operators": [operators], "subnets": [subnet] });
                machine.define(&json!([app("web", &json!({}), &json!({ "serve": unrouted(word) }))]), &json!({ "machines": [web], "networks": [office] }))
            };
            let is_told = |failures: &[String]| !failures.is_empty() && failures.iter().all(|failure| failure.contains("network:office") && failure.contains(&machine.private));
            let planned = async |operators: &str, is_refused: bool| -> Outcome {
                define("first", operators)?;
                let failures = texts(&machine.plan().await?, "failures");
                assert_eq!((failures.is_empty(), is_told(&failures)), (!is_refused, is_refused), "{operators}: {failures:?}");
                Ok(())
            };
            let admitted = async || -> Outcome<BTreeSet<String>> {
                let firewalls = supplier.list::<Value>(["firewalls"], []).await?;
                let rules = firewalls.iter().filter_map(|firewall| firewall.get("inbound_rules")?.as_array()).flatten().filter(|rule| rule.get("ports") == Some(&json!("2222")));
                Ok(rules.filter_map(|rule| rule.pointer("/sources/addresses")?.as_array()).flatten().filter_map(Value::as_str).map(str::to_owned).collect())
            };

            define("first", "203.0.113.0/24")?;
            machine.converge().await?;
            planned(APART, false).await?;

            define("first", "10.0.0.0/8")?;
            machine.converge().await?;
            assert_eq!(admitted().await?, BTreeSet::from(["10.0.0.0/8".to_owned()]), "the former rule never admitted this login, so it closed");
            planned(&format!("{}/32", machine.private), false).await?;
            planned(APART, true).await?;

            let before = machine.running().await?;
            define("second", APART)?;
            let applied = machine.apply().await?;
            assert!(is_told(&applied.failures), "{applied:?}");
            assert_eq!(admitted().await?, BTreeSet::from(["10.0.0.0/8", APART].map(str::to_owned)), "the old rule stands beside the new one: {applied:?}");
            let after = machine.running().await?;
            let replaced = before.get("app.web.serve.1").zip(after.get("app.web.serve.1")).map(|(former, next)| former != next);
            assert_eq!((replaced, applied.withheld.len()), (Some(true), 0), "the app does not wait for the rule: {applied:?}");

            let networks = supplier.list::<Value>(["vpcs"], []).await?;
            let tags = networks.iter().filter_map(|network| network.get("id")?.as_str()).map(network_tag).collect::<Vec<_>>();
            let theirs = json!({ "name": "theirs", "tags": tags, "inbound_rules": [{ "protocol": "tcp", "ports": "2222", "sources": { "addresses": ["10.0.0.0/8"] } }] });
            supplier.submit(http::Method::POST, ["firewalls"], Some(&theirs)).await?;
            planned(APART, false).await
        },
    )
}

#[tokio::test]
async fn a_plan_announces_an_interruption_exactly_where_the_old_copy_stops_first() -> Result<(), Box<dyn Error>> {
    let machine = Machine::start("interruptions").await?;
    let apps = |word: &str, memory: &str| {
        let waiting = json!({ "entry": ["sh", "-c", format!("echo {word}; exec sleep infinity")] });
        let stored = json!({ "id": "app:stored", "source": { "image": { "reference": STORING } }, "processes": { "serve": waiting } });
        let limited = json!({ "entry": ["sleep", "infinity"], "memory": memory });
        let processes = [("web", answering(word, 8080)), ("fixed", answering(word, 18_080)), ("limited", limited)];
        Value::from(processes.into_iter().map(|(name, process)| app(name, &json!({}), &json!({ "serve": process }))).chain([stored]).collect::<Vec<_>>())
    };
    let environment = with(machine.routed("app:web/process:serve"), &json!({ "place": [] }));
    machine.define(&apps("first", "64MiB"), &environment)?;
    machine.converge().await?;
    let before = machine.running().await?;

    let everybody = json!({ "ingress": { "machine": "machine:web", "addresses": ["203.0.113.7"] },
        "routes": [{ "target": "app:web/process:serve", "visibility": "private" }, { "target": "app:web/process:serve" }] });
    machine.define(&apps("first", "64MiB"), &with(environment.clone(), &everybody))?;
    let opening = machine.plan().await?;
    assert_eq!(interruptions(&opening).get("machine:web/ingress"), Some(&"service"), "the proxy stops before it opens another port: {opening}");

    machine.define(&apps("second", "128MiB"), &environment)?;
    let plan = machine.plan().await?;
    let announced = interruptions(&plan);
    let ((), events) = machine.changes(machine.converge()).await?;
    let after = machine.running().await?;
    let unit = |name: &str| format!("app.{name}.serve.1");
    for (name, interruption) in [("web", "connections"), ("fixed", "service"), ("stored", "service"), ("limited", "none")] {
        let (former, next) = before.get(&unit(name)).zip(after.get(&unit(name))).ok_or("a process lost its container")?;
        assert_eq!(announced.get(format!("app:{name}/process:serve").as_str()), Some(&interruption), "{name}: {plan}");
        assert_eq!((former == next, stopped_first(&events, former, next)), (interruption == "none", interruption == "service"), "{name}: {events:?}");
    }
    assert_eq!((announced.get("machine:web/ingress"), after.get("ingress.proxy")), (None, before.get("ingress.proxy")), "the proxy runs on");
    Ok(())
}
