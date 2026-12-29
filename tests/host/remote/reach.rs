use core::error::Error;
use std::collections::{BTreeMap, BTreeSet};
use std::{env, io};

use bollard::models::ContainerUpdateBody;
use rstest::rstest;
use serde::Deserialize;
use serde_json::{Value, json};
use tokio::runtime::Runtime;
use zirbana::reference::Address;
use zirbana_accounts::digitalocean::{Client, network_tag};
use zirbana_accounts_tests::{Bytes, Cloud, Outcome, Reply, Request, Shelf, connected, reply};
use zirbana_deployment::changes::comparison::{Field, Reading};
use zirbana_deployment::plan::drift;
use zirbana_docker_tests::docker;

use crate::support::machine::{Machine, app, handover, unrouted, with};
use crate::support::names::Names;
use crate::support::{Report, succeeded};

// --- [VALUES] --------------------------------------------------------------------------

const APART: &str = "198.51.100.0/24";
const OFFICE: &str = "192.168.40.0/24";

const LISTENER: &str = "/run/operators.pid";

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
struct Digitalocean {
    supplier: Shelf,
    admits: Option<Vec<String>>,
}

#[async_trait::async_trait]
impl Cloud for Digitalocean {
    async fn answer(&self, request: Request<Bytes>) -> Reply {
        let admits = self.admits.as_ref().filter(|_| request.method() != http::Method::GET && request.uri().path().contains("/firewalls"));
        let answered = self.supplier.answer(request).await;
        admits.into_iter().for_each(|listen| drop(docker(&listen.iter().map(String::as_str).collect::<Vec<_>>(), "")));
        answered
    }

    async fn reset(&self) -> Outcome { self.supplier.reset().await }

    fn is_near(&self) -> bool { false }
}

// --- [OPERATIONS] ----------------------------------------------------------------------

pub(super) fn supplied<C: Cloud + 'static>(purpose: &str, cloud: impl FnOnce(&Machine) -> C, credential: &str, run: impl AsyncFnOnce(&Machine) -> Outcome) -> Outcome {
    let beside = Runtime::new()?;
    let machine = beside.block_on(Machine::with_engine(purpose))?;
    let known = fs_err::read(env::var_os("SSL_CERT_FILE").unwrap_or_else(|| "/etc/ssl/certs/ca-certificates.crt".into()))?;
    connected(cloud(&machine), |_, runtime| {
        let both = machine.path("authorities.pem");
        fs_err::write(&both, [known, fs_err::read(env::var_os("SSL_CERT_FILE").ok_or("the internet states its authority")?)?].join(&b'\n'))?;
        let variables = [(credential, Some("token".into())), ("SSL_CERT_FILE", Some(both.into_os_string())), ("NO_PROXY", Some("public.ecr.aws,.cloudfront.net".into()))];
        temp_env::with_vars(variables, || runtime.block_on(run(&machine)))
    })
}

fn listening(machine: &Machine) -> [String; 5] { ["/usr/sbin/sshd".to_owned(), "-o".to_owned(), format!("ListenAddress={}:2222", machine.private), "-o".to_owned(), format!("PidFile={LISTENER}")] }

async fn droplet(machine: &Machine, supplier: &Client) -> Outcome<Value> {
    machine.exec(&listening(machine).each_ref().map(String::as_str))?;
    let ordered = supplier.write::<Value>(http::Method::POST, ["droplets"], &json!({ "networks": { "v4": [{ "ip_address": machine.private, "type": "public" }], "v6": [] } })).await?;
    let named = machine.named("machine:web");
    let droplet = json!({
        "existing": ordered.pointer("/droplet/id").ok_or("the supplier names the droplet")?.to_string(),
        "capacity": { "digitalocean.droplet": { "region": "nyc3", "size": "s-1vcpu-1gb" } },
        "connection": with(named.get("connection").cloned().unwrap_or_default(), &json!({ "port": 2222 })),
    });
    Ok(with(named, &droplet))
}

fn guarded(machine: &Machine, web: &Value, word: &str, blocks: &[&str], operators: &[&str]) -> io::Result<()> {
    let subnet = json!({ "cidr": OFFICE, "machines": ["machine:web"] });
    let office = json!({ "id": "network:office", "provider": { "digitalocean.vpc": { "region": "nyc3" } }, "blocks": blocks, "operators": operators, "subnets": [subnet] });
    machine.define(&json!([app("web", &json!({}), &json!({ "serve": unrouted(word) }))]), &json!({ "machines": [web], "networks": [office] }))
}

async fn admitted(supplier: &Client) -> Outcome<BTreeSet<String>> {
    let firewalls = supplier.list::<Value>(["firewalls"], []).await?;
    let rules = firewalls.iter().filter_map(|firewall| firewall.get("inbound_rules")?.as_array()).flatten().filter(|rule| rule.get("ports") == Some(&json!("2222")));
    Ok(rules.filter_map(|rule| rule.pointer("/sources/addresses")?.as_array()).flatten().filter_map(Value::as_str).map(str::to_owned).collect())
}

async fn shared_ssh(supplier: &Client, source: &str) -> Outcome<String> {
    let networks = supplier.list::<Value>(["vpcs"], []).await?;
    let tags = networks.iter().filter_map(|network| network.get("id")?.as_str()).map(network_tag).collect::<Vec<_>>();
    let theirs = json!({ "name": "theirs", "tags": tags, "inbound_rules": [{ "protocol": "tcp", "ports": "2222", "sources": { "addresses": [source] } }] });
    let made = supplier.write::<Value>(http::Method::POST, ["firewalls"], &theirs).await?;
    Ok(made.pointer("/firewall/id").and_then(Value::as_str).ok_or("the supplier names the firewall")?.to_owned())
}

async fn firewall_changes(machine: &Machine) -> Outcome<Vec<Field>> {
    let plan = machine.plan().await?;
    let report = drift::Report::deserialize(plan.get("drift").ok_or("the plan omitted drift")?)?;
    let firewall = "network:office/ingress".parse::<Address>()?;
    Ok(report.differences.into_iter().filter(|change| change.address == firewall).flat_map(|change| change.fields).collect())
}

fn answering(word: &str, port: u16) -> Value {
    let script = format!("mkdir -p /www && printf '{word}' > /www/index.html && exec httpd -f -p {port} -h /www");
    json!({ "entry": ["sh", "-c", script], "port": port, "keep": { "ready": { "http": "/" } } })
}

pub(super) fn texts(plan: &Value, field: &str) -> Vec<String> { plan.get(field).and_then(Value::as_array).into_iter().flatten().filter_map(Value::as_str).map(str::to_owned).collect() }

pub(super) fn interruptions(plan: &Value) -> BTreeMap<&str, &str> {
    let changes = plan.get("changes").and_then(Value::as_array).into_iter().flatten();
    let changes = changes.filter(|change| !matches!(change.get("action").and_then(Value::as_str), Some("check" | "keep")));
    changes.filter_map(|change| Some((change.get("address")?.as_str()?, change.get("interruption")?.as_str()?))).collect()
}

// --- [TESTS] ---------------------------------------------------------------------------

#[test]
fn a_plan_says_who_reaches_a_route_and_refuses_one_that_nobody_can() -> Outcome {
    const ZONE: &str = "example.org";
    let names = Names::new(ZONE, Shelf::cloudflare(|objects| objects.stock("zones", "zones/shop", &json!({ "id": "shop", "name": ZONE, "name_servers": ["ns.test"] }))))?;
    supplied(
        "reach",
        |_| names,
        "CLOUDFLARE_API_TOKEN",
        async |machine| {
            let apps = json!([app("web", &json!({ "files": { "bucket": { "public": true } } }), &json!({ "serve": answering("first", 8080) }))]);
            let planned = async |environment: &Value| {
                machine.define(&apps, environment)?;
                machine.plan().await
            };
            let private = machine.routed("app:web/process:serve");
            let reached = planned(&private).await?;
            let unreached = planned(&with(private.clone(), &json!({ "networks": [] }))).await?;
            let public = planned(&with(private, &json!({ "routes": [{ "target": "app:web/process:serve" }] }))).await?;
            let refusal = |plan: &Value| texts(plan, "failures").into_iter().filter(|failure| failure.contains("the route example.org")).count();
            assert_eq!((reached.pointer("/exposure/private"), refusal(&reached)), (Some(&json!([machine.private])), 0), "{reached}");
            assert_eq!((unreached.pointer("/exposure/private"), refusal(&unreached)), (Some(&json!([])), 1), "{unreached}");
            let open = public.pointer("/exposure/public").and_then(Value::as_array).ok_or_else(|| format!("the plan names no public addresses: {public}"))?;
            assert!(!open.iter().any(|address| address == &json!(machine.private) || address.as_str().is_some_and(|address| address.starts_with("127."))), "{public}");
            assert_eq!(refusal(&public), usize::from(open.is_empty()), "{public}");
            assert_eq!(texts(&reached, "notes").iter().filter(|note| note.contains("app:web/bucket:files is public")).count(), 1, "{reached}");
            Ok(())
        },
    )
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
    supplied(
        "operators",
        |_| Digitalocean { supplier: Shelf::digitalocean(|_| ()), admits: None },
        "DIGITALOCEAN_TOKEN",
        async |machine| {
            let supplier = Client::connect("token")?;
            let web = droplet(machine, &supplier).await?;
            let define = |word: &str, operators: &str| guarded(machine, &web, word, &[OFFICE], &[operators]);
            let is_told = |failures: &[String]| !failures.is_empty() && failures.iter().all(|failure| failure.contains("network:office") && failure.contains(&machine.private));
            let planned = async |operators: &str, is_refused: bool| -> Outcome {
                define("first", operators)?;
                let failures = texts(&machine.plan().await?, "failures");
                assert_eq!((failures.is_empty(), is_told(&failures)), (!is_refused, is_refused), "{operators}: {failures:?}");
                Ok(())
            };

            define("first", "203.0.113.0/24")?;
            machine.converge().await?;
            planned(APART, false).await?;

            define("first", "10.0.0.0/8")?;
            machine.converge().await?;
            assert_eq!(admitted(&supplier).await?, BTreeSet::from(["10.0.0.0/8".to_owned()]), "the former rule never admitted this login, so it closed");
            planned(&format!("{}/32", machine.private), false).await?;
            planned(APART, true).await?;

            let before = machine.running().await?;
            define("second", APART)?;
            let applied = machine.apply().await?;
            assert!(is_told(&applied.failures), "{applied:?}");
            assert_eq!(admitted(&supplier).await?, BTreeSet::from(["10.0.0.0/8", APART].map(str::to_owned)), "the old rule stands beside the new one: {applied:?}");
            let after = machine.running().await?;
            let replaced = before.get("app.web.serve.1").zip(after.get("app.web.serve.1")).map(|(former, next)| former != next);
            assert_eq!((replaced, applied.withheld.len()), (Some(true), 0), "the app does not wait for the rule: {applied:?}");

            shared_ssh(&supplier, "10.0.0.0/8").await?;
            planned(APART, false).await
        },
    )
}

#[test]
fn withdrawing_an_operator_or_a_private_block_leaves_no_firewall_drift() -> Outcome {
    supplied(
        "withdraw-operator",
        |_| Digitalocean { supplier: Shelf::digitalocean(|_| ()), admits: None },
        "DIGITALOCEAN_TOKEN",
        async |machine| {
            let supplier = Client::connect("token")?;
            let web = droplet(machine, &supplier).await?;
            let caller = format!("{}/32", machine.private);
            let blocks = [OFFICE, "192.168.42.0/24"];
            guarded(machine, &web, "first", &blocks, &[&caller, APART])?;
            machine.converge().await?;
            assert_eq!(admitted(&supplier).await?, BTreeSet::from([caller.clone(), APART.to_owned()]));
            guarded(machine, &web, "first", &blocks, &[&caller])?;
            machine.converge().await?;
            assert_eq!((admitted(&supplier).await?, firewall_changes(machine).await?), (BTreeSet::from([caller.clone()]), Vec::new()));
            guarded(machine, &web, "first", &[OFFICE], &[&caller])?;
            machine.converge().await?;
            assert_eq!(firewall_changes(machine).await?, []);
            Ok(())
        },
    )
}

#[test]
fn access_supplied_by_another_firewall_drifts_only_when_that_access_disappears() -> Outcome {
    supplied(
        "shared-operator",
        |_| Digitalocean { supplier: Shelf::digitalocean(|_| ()), admits: None },
        "DIGITALOCEAN_TOKEN",
        async |machine| {
            let supplier = Client::connect("token")?;
            let web = droplet(machine, &supplier).await?;
            guarded(machine, &web, "first", &[OFFICE], &[APART])?;
            machine.converge().await?;
            let other = shared_ssh(&supplier, "10.0.0.0/8").await?;
            guarded(machine, &web, "first", &[OFFICE], &[APART, &format!("{}/32", machine.private)])?;
            let stated = firewall_changes(machine).await?;
            let proposed = stated.iter().find(|field| field.observed != Reading::Unknown).ok_or("the new operator should change the declaration")?;
            assert!(!proposed.is_drifted(), "{stated:?}");
            machine.converge().await?;
            assert_eq!(firewall_changes(machine).await?, []);
            supplier.delete(["firewalls", &other]).await?;
            let lost = firewall_changes(machine).await?;
            let expected = Field { name: proposed.name.clone(), declared: proposed.declared.clone(), recorded: proposed.declared.clone(), observed: proposed.recorded.clone() };
            assert_eq!(lost, [expected]);
            Ok(())
        },
    )
}

#[rstest]
#[case::in_the_run_that_opens_it(true)]
#[case::in_the_run_after_one_that_ended_behind_the_opening(false)]
fn a_saved_plan_opens_ssh_from_a_computer_that_is_shut_out_and_continues_behind_its_own_opening(#[case] is_served: bool) -> Outcome {
    supplied(
        "shut-out",
        |machine| {
            let listen = ["exec".to_owned(), machine.container.clone()].into_iter().chain(listening(machine));
            Digitalocean { supplier: Shelf::digitalocean(|_| ()), admits: is_served.then(|| listen.collect()) }
        },
        "DIGITALOCEAN_TOKEN",
        async |machine| {
            let supplier = Client::connect("token")?;
            let web = droplet(machine, &supplier).await?;
            guarded(machine, &web, "first", &[OFFICE], &["10.0.0.0/8"])?;
            machine.converge().await?;
            let before = machine.running().await?;
            guarded(machine, &web, "second", &[OFFICE], &["10.0.0.0/8", APART])?;
            machine.saved(&["plan", "production"]).await?;
            machine.exec(&["sh", "-c", &format!("kill \"$(cat {LISTENER})\"")])?;

            let opened = machine.replayed().await?;
            assert_eq!(admitted(&supplier).await?, BTreeSet::from(["10.0.0.0/8", APART].map(str::to_owned)), "the plan opens SSH for the range it declares: {opened:?}");
            let resumed = if is_served {
                opened
            } else {
                assert_eq!((opened.status.success(), machine.running().await?), (false, before.clone()), "the machine does not answer yet, so nothing else changes: {opened:?}");
                machine.exec(&listening(machine).each_ref().map(String::as_str))?;
                machine.replayed().await?
            };
            let report = Report::read(&resumed)?;
            let replaced = before.get("app.web.serve.1").zip(machine.running().await?.get("app.web.serve.1")).map(|(former, next)| former != next);
            assert_eq!((report.failures, report.release.is_some(), replaced), (Vec::new(), true, Some(true)), "the reviewed release runs behind the opening");
            succeeded(machine.replayed().await?).map(drop)
        },
    )
}

#[tokio::test]
async fn a_plan_announces_an_interruption_exactly_where_the_old_copy_stops_first() -> Result<(), Box<dyn Error>> {
    let machine = Machine::with_engine("interruptions").await?;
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
    assert_eq!(machine.served("example.org").await?, "first");

    let everybody = json!({ "ingress": { "machine": "machine:web", "addresses": [machine.private] },
        "routes": [{ "target": "app:web/process:serve", "visibility": "private" }, { "target": "app:web/process:serve" }] });
    machine.define(&apps("first", "64MiB"), &with(environment.clone(), &everybody))?;
    let opening = machine.plan().await?;
    assert_eq!(interruptions(&opening).get("machine:web/ingress"), Some(&"service"), "the proxy stops before it opens another port: {opening}");

    let unit = |name: &str| format!("app.{name}.serve.1");
    let limited = before.get(&unit("limited")).ok_or("the process with a memory limit")?;
    let memory = async || -> Result<_, Box<dyn Error>> {
        let held = machine.docker.api().inspect_container(limited, None).await?;
        Ok((held.host_config.and_then(|host| host.memory), held.state.and_then(|state| state.started_at).ok_or("the limited process never started")?))
    };
    let (recorded, started) = memory().await?;
    assert_eq!(recorded, Some(64 << 20));
    machine.docker.api().update_container(limited, ContainerUpdateBody { memory: Some(96 << 20), ..ContainerUpdateBody::default() }).await?;
    machine.define(&apps("second", "128MiB"), &environment)?;
    let plan = machine.plan().await?;
    let differences = plan.pointer("/drift/differences").and_then(Value::as_array).ok_or("the plan omits drift")?;
    let limits = differences
        .iter()
        .filter(|difference| difference["address"] == "app:limited/process:serve")
        .flat_map(|difference| difference["fields"].as_array().into_iter().flatten().map(move |field| (&difference["subject"], field)))
        .filter(|(_, field)| field["field"] == "HostConfig.Memory")
        .collect::<Vec<_>>();
    let reading = |mib: i64| json!({ "state": "value", "value": mib << 20 });
    let subject = format!("machine:web/{}", machine.project.container_name(unit("limited")));
    assert_eq!(
        limits,
        [(&json!(subject), &json!({ "field": "HostConfig.Memory", "declared": reading(128), "recorded": reading(64), "observed": reading(96) }))],
        "the plan distinguishes the edit from the live change on this replica: {differences:?}"
    );
    assert_eq!(memory().await?, (Some(96 << 20), started.clone()), "review leaves the operator's limit in place");
    let announced = interruptions(&plan);
    let ((), events) = machine.changes(machine.converge()).await?;
    let after = machine.running().await?;
    assert_eq!(memory().await?, (Some(128 << 20), started), "apply sets the declared limit without restarting the process");
    let observed = |name: &str| {
        let unit = unit(name);
        let (former, next) = before.get(&unit).zip(after.get(&unit))?;
        let interruption = announced.get(format!("app:{name}/process:serve").as_str())?;
        Some((*interruption, former == next, handover(&events, former, next)))
    };
    assert_eq!(
        ["web", "fixed", "stored", "limited"].map(observed),
        [Some(("connections", false, vec!["start", "die"])), Some(("service", false, vec!["die", "start"])), Some(("service", false, vec!["die", "start"])), Some(("none", true, vec![]))],
        "the reviewed interruption, container reuse and Docker handover must agree: {events:?} {announced:?}"
    );
    assert_eq!((announced.get("machine:web/ingress"), after.get("ingress.proxy")), (None, before.get("ingress.proxy")), "the proxy runs on");
    assert_eq!(machine.served("example.org").await?, "second");
    Ok(())
}
