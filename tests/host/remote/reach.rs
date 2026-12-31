use core::assert_matches;
use core::net::Ipv4Addr;
use core::time::Duration;
use std::collections::{BTreeMap, BTreeSet};
use std::io;
use std::sync::{Arc, nonpoison::Mutex};

use bollard::models::ContainerUpdateBody;
use futures::future::OptionFuture;
use http::header::AUTHORIZATION;
use http::{Method, StatusCode};
use serde::Deserialize;
use serde::de::DeserializeOwned;
use serde_json::{Value, json};
use sysexits::ExitCode;
use tokio::runtime::Runtime;
use tokio::task::spawn_blocking;
use tokio::time::timeout;
use zirbana::decoding::read;
use zirbana::network::overlap;
use zirbana::reference::Address;
use zirbana::route::Ingress;
use zirbana_accounts::digitalocean::{Client, network_tag};
use zirbana_accounts_tests::{Bytes, Cloud, Outcome, Reply, Request, Shelf, reply};
use zirbana_deployment::changes::comparison::{Field, Reading};
use zirbana_deployment::inspection::Certificates;
use zirbana_docker_tests::{Network, SystemContainer, docker};
use zirbana_provisioning::graph::{Interruption, Reason};

use crate::support::checkout::with;
use crate::support::deployment::{Deployment, Plan, answering, app, eventually, handover, undisturbed, unrouted};
use crate::support::machines::{Machine, private_url};
use crate::support::{BUSYBOX, Report};

// --- [VALUES] --------------------------------------------------------------------------

const SERVE: &str = "app:web/process:serve";

const OFFICE: &str = "192.168.40.0/24";
const WAREHOUSE: &str = "192.168.42.0/24";

const ELSEWHERE: &str = "198.51.100.0/24";
const EVERY_CASE: &str = "10.0.0.0/8";

pub(super) const CURL: &str = "quay.io/curl/curl:8.24.0@sha256:7e4453d5b75226300a567e6b7b865d8c0da503d1550bbf5cd57849d69c8d9d4c";

const STORING: &str = "public.ecr.aws/docker/library/registry:3@sha256:b16f50434f3fc0f545c4b340b166b0d80f229c027859729bff1407396d006586";

// --- [TYPES] ---------------------------------------------------------------------------

// --- [PROVIDER_FIREWALL]

#[derive(Deserialize)]
struct Firewalls {
    firewalls: Vec<Firewall>,
}

#[derive(Deserialize)]
struct Firewall {
    #[serde(default)]
    droplet_ids: BTreeSet<u64>,
    #[serde(default)]
    tags: BTreeSet<String>,
    inbound_rules: Vec<Rule>,
}

#[derive(Deserialize)]
struct Rule {
    protocol: String,
    ports: Option<String>,
    sources: Sources,
}

impl Rule {
    fn opens_ssh(&self) -> bool { self.protocol == "tcp" && matches!(self.ports.as_deref(), Some("22" | "0")) }
}

#[derive(Deserialize)]
struct Droplets {
    droplets: [Droplet; 1],
}

#[derive(Deserialize)]
struct Vpcs {
    vpcs: Vec<Vpc>,
}

#[derive(Deserialize)]
struct Vpc {
    id: String,
}

#[derive(Deserialize)]
struct Droplet {
    id: u64,
    #[serde(default)]
    tags: BTreeSet<String>,
}

#[derive(Deserialize)]
struct Sources {
    #[serde(default)]
    addresses: BTreeSet<String>,
}

#[derive(Debug, Clone)]
struct Digitalocean {
    account: Arc<Shelf>,
    droplet: SystemContainer,
    operator: Arc<Mutex<Option<String>>>,
}

#[async_trait::async_trait]
impl Cloud for Digitalocean {
    async fn answer(&self, request: Request<Bytes>) -> Reply {
        let place = if *request.method() == Method::GET { String::new() } else { request.uri().path().to_owned() };
        let answer = self.account.answer(request).await;
        let settled = match place.split('/').nth(2) {
            Some("vpcs") => self.join_network().await,
            Some("firewalls" | "tags") => self.enforce().await,
            _ => Ok(()),
        };
        settled.map_or_else(|error| reply(StatusCode::INTERNAL_SERVER_ERROR, error.to_string()), |()| answer)
    }

    async fn reset(&self) -> Outcome { self.account.reset().await }

    fn is_near(&self) -> bool { false }
}

impl Digitalocean {
    async fn sees_operator_at(&self, address: &str) -> io::Result<()> {
        *self.operator.lock() = Some(address.to_owned());
        self.enforce().await
    }

    fn delays_rules(&self) { *self.operator.lock() = None; }

    async fn ssh_sources(&self) -> io::Result<Option<BTreeSet<String>>> {
        let (Firewalls { firewalls }, Droplets { droplets: [droplet] }) = (self.list("firewalls").await?, self.list("droplets").await?);
        let guards = |firewall: &Firewall| firewall.droplet_ids.contains(&droplet.id) || !firewall.tags.is_disjoint(&droplet.tags);
        let guarding = firewalls.into_iter().filter(guards).collect::<Vec<_>>();
        let is_guarded = !guarding.is_empty();
        let rules = guarding.into_iter().flat_map(|firewall| firewall.inbound_rules).filter(Rule::opens_ssh);
        Ok(is_guarded.then(|| rules.flat_map(|rule| rule.sources.addresses).collect()))
    }

    async fn join_network(&self) -> io::Result<()> {
        let (Vpcs { vpcs }, Droplets { droplets: [droplet] }) = (self.list("vpcs").await?, self.list("droplets").await?);
        self.request(Method::PUT, &format!("droplets/{}", droplet.id), &json!({ "vpc_uuid": vpcs.first().map(|network| &network.id) })).await.map(drop)
    }

    async fn list<T: DeserializeOwned>(&self, kind: &str) -> io::Result<T> { read(self.request(Method::GET, kind, &Value::Null).await?.body()).map_err(io::Error::other) }

    async fn request(&self, method: Method, place: &str, body: &Value) -> io::Result<Reply> {
        let request = Request::builder().method(method).uri(format!("/v2/{place}")).header(AUTHORIZATION, "Bearer token").body(body.to_string().into());
        Ok(self.account.answer(request.map_err(io::Error::other)?).await)
    }

    async fn enforce(&self) -> io::Result<()> {
        const CLEAR: &str = "add table inet provider\ndelete table inet provider\n";
        const CLOSED: &str = "table inet provider { chain input { type filter hook input priority -10; tcp dport 22 ct state new drop; }; }\n";
        let sources = self.ssh_sources().await?;
        let rules = self.operator.lock().as_ref().map(|operator| match sources {
            Some(sources) if !sources.iter().any(|source| admits(source, operator)) => [CLEAR, CLOSED].concat(),
            Some(_) | None => CLEAR.to_owned(),
        });
        let applying = rules.map(|rules| {
            let droplet = self.droplet.clone();
            spawn_blocking(move || droplet.exec(&["nft", "--file", "-"], &rules))
        });
        OptionFuture::from(applying).await.transpose().map_err(io::Error::other)?.transpose().map(drop)
    }
}

struct Office<'case> {
    shop: &'case Deployment,
    web: &'case Machine,
    provider: &'case Digitalocean,
    console: Client,
    droplet: Value,
    operator: &'case str,
}

impl Office<'_> {
    fn define(&self, word: &str, operators: &[&str], blocks: &[&str]) -> io::Result<()> {
        let subnet = json!({ "cidr": OFFICE, "machines": ["machine:web"] });
        let network = json!({ "id": "network:office", "provider": { "digitalocean.vpc": { "region": "nyc3" } }, "blocks": blocks, "operators": operators, "subnets": [subnet] });
        self.shop.define(&json!([app("web", &json!({}), &json!({ "serve": unrouted(word) }))]), &json!({ "machines": [self.droplet], "networks": [network] }))
    }

    async fn admit_through_another_firewall(&self, source: &str) -> Outcome<String> {
        let networks = self.console.list::<Value>(["vpcs"], []).await?;
        let tags = networks.iter().filter_map(|network| network.get("id")?.as_str()).map(network_tag).collect::<Vec<_>>();
        let theirs = json!({ "name": "theirs", "tags": tags, "inbound_rules": [{ "protocol": "tcp", "ports": "22", "sources": { "addresses": [source] } }] });
        let created = self.console.write::<Value>(Method::POST, ["firewalls"], &theirs).await?;
        Ok(created.get("id").and_then(Value::as_str).ok_or("the provider names no firewall")?.to_owned())
    }

    async fn access(&self) -> Outcome<(BTreeSet<String>, bool)> {
        let login = timeout(Duration::from_secs(5), self.web.connect()).await;
        Ok((self.provider.ssh_sources().await?.unwrap_or_default(), matches!(login, Ok(Ok(_)))))
    }

    async fn differences(&self) -> Outcome<Vec<Field>> {
        let plan = Plan::deserialize(self.shop.plan().await?)?;
        Ok(plan.differences(&"network:office/ingress".parse()?).into_iter().cloned().collect())
    }

    async fn copy(&self) -> Outcome<Option<String>> { Ok(copy(&self.web.components().await?, "web")?.map(str::to_owned)) }
}

// --- [OPERATIONS] ----------------------------------------------------------------------

fn admits(source: &str, operator: &str) -> bool { source.parse().is_ok_and(|source| operator.parse().is_ok_and(|operator| overlap(&source, &operator))) }

fn copy<'components>(components: &'components BTreeMap<Address, String>, app: &str) -> Outcome<Option<&'components str>> {
    let process = format!("app:{app}/process:serve").parse::<Address>()?;
    Ok(components.iter().find(|(address, _)| process.contains(address)).map(|(_, id)| id.as_str()))
}

fn visiting(name: &str) -> Value {
    const VISIT: &str = r#"unset CURL_CA_BUNDLE; until curl --silent --show-error --fail --max-time 5 "$PAGE"; do sleep 1; done; echo; exec sleep infinity"#;
    let visits = json!({ "entry": ["sh", "-c", VISIT], "env": { "PAGE": { "output": { "from": "route:example.org", "field": "url" } } }, "keep": { "stop": { "signal": "KILL" } } });
    json!({ "id": format!("app:{name}"), "source": { "image": { "reference": CURL } }, "processes": { "serve": visits } })
}

fn admitting(operators: &[&str], gets_in: bool) -> (BTreeSet<String>, bool) { (operators.iter().chain([&OFFICE]).map(ToString::to_string).collect(), gets_in) }

// --- [FIXTURES] ------------------------------------------------------------------------

fn with_office(purpose: &str, run: impl AsyncFnOnce(&Office<'_>) -> Outcome) -> Outcome {
    let systems = Runtime::new()?;
    let shop = systems.block_on(Deployment::start(purpose))?;
    let ([web], operator) = (&shop.machines, format!("{}/32", shop.network.gateway()));
    let provider = Digitalocean { account: Arc::new(Shelf::digitalocean(|_| ())), droplet: web.system.clone(), operator: Arc::new(Mutex::new(Some(operator.clone()))) };
    shop.supplied(provider.clone(), "DIGITALOCEAN_TOKEN", async || {
        let console = Client::connect("token")?;
        let addresses = json!({ "v4": [{ "ip_address": web.address(), "type": "public" }], "v6": [] });
        let ordered = console.write::<Value>(Method::POST, ["droplets"], &json!({ "networks": addresses })).await?;
        let droplet = json!({
            "existing": ordered.get("id").ok_or("the provider names no droplet")?.to_string(),
            "capacity": { "digitalocean.droplet": { "region": "nyc3", "size": "s-1vcpu-1gb" } },
            "connection": { "host": { "hostKey": web.host_key }, "timeout": "5s" },
        });
        run(&Office { shop: &shop, web, provider: &provider, console, droplet: with(web.declaration(), &droplet), operator: &operator }).await
    })
}

// --- [TESTS] ---------------------------------------------------------------------------

// --- [ROUTES]

#[tokio::test]
async fn a_private_route_is_refused_while_nobody_reaches_it_and_answers_over_a_mesh_alone() -> Outcome {
    let shop = Deployment::over(Network::public()?, "mesh", ["web", "desk"]).await?;
    let [web, desk] = &shop.machines;
    let callers = [("beside", web), ("elsewhere", desk)];
    let placed = [("web", "machine:web"), ("beside", "machine:web"), ("elsewhere", "machine:desk")].map(|(name, on)| json!({ "workload": format!("app:{name}/process:serve"), "on": on }));
    let environment = with(shop.routed(SERVE), &json!({ "networks": [], "place": placed }));
    let planned = async |mesh: &Value| -> Outcome<(Vec<Ipv4Addr>, Vec<String>)> {
        let apps = json!([app("web", &json!({}), &json!({ "serve": answering("page") })), visiting("beside"), visiting("elsewhere")]);
        shop.define(&apps, &with(environment.clone(), mesh))?;
        let plan = shop.plan().await?;
        let exposed = plan.pointer("/exposures/machine:web/private").map(Vec::deserialize).transpose()?;
        Ok((exposed.unwrap_or_default(), Plan::deserialize(plan)?.failures))
    };
    let (nowhere, refused) = planned(&json!({})).await?;
    assert_matches!((nowhere.as_slice(), refused.as_slice()), ([], [refusal]) if refusal.contains("example.org"), "nobody could reach the route");

    let mesh = json!({ "mesh": { "wireguard.network": { "range": "10.77.0.0/24" } } });
    assert_eq!(planned(&mesh).await?.1, Vec::<String>::new(), "the machines join the mesh in the apply that opens the route");
    shop.converge().await?;
    let (exposed, _) = planned(&mesh).await?;
    let [address] = exposed.as_slice() else { return Err(format!("expected one private address of the route: {exposed:?}").into()) };
    let place = format!("example.org:{}:{address}", Ingress::PRIVATE_HTTPS_PORT);
    let Certificates { certificates } = shop.answer(&["state", "authority", "production"]).await?;
    desk.place("/root/authority.pem", certificates).await?;
    let visit = ["curl", "--silent", "--show-error", "--fail", "--cacert", "/root/authority.pem", "--max-time", "5", "--resolve", &place, &private_url("example.org", "/")];
    assert_eq!(desk.exec(&visit)?, "page", "a member of the mesh");
    for (name, machine) in callers {
        let components = machine.components().await?;
        let caller = copy(&components, name)?.ok_or("the caller does not run")?;
        let visited = eventually(async || {
            let printed = machine.exec(&["sh", "-c", r#"docker logs "$0" 2>&1"#, caller])?;
            printed.ends_with("page").ok_or_else(|| format!("the caller {name} the entrance got no page: {printed}").into())
        });
        visited.await?;
    }
    assert_matches!(web.served("example.org").await, Err(error) if error.is_connect(), "the route answers at the public address of its machine");
    Ok(())
}

#[tokio::test]
async fn a_plan_announces_an_interruption_exactly_where_the_old_copy_stops_first() -> Outcome {
    const MIB: i64 = 1 << 20;
    let shop = Deployment::start("interruptions").await?;
    let [web] = &shop.machines;
    let keep = json!({ "stop": { "signal": "KILL" } });
    let apps = |word: &str, memory: &str| {
        let fixed = json!({ "entry": ["sh", "-c", format!("echo {word}; exec httpd -f -p 18080")], "port": 18_080, "keep": with(json!({ "ready": { "tcp": 18_080 } }), &keep) });
        let limited = json!({ "entry": ["sleep", "infinity"], "memory": memory, "keep": keep });
        let waiting = json!({ "entry": ["sh", "-c", format!("echo {word}; exec sleep infinity")], "keep": keep });
        let stored = json!({ "id": "app:stored", "source": { "image": { "reference": STORING } }, "processes": { "serve": waiting } });
        let served = [("web", answering(word)), ("fixed", fixed), ("limited", limited)];
        Value::from_iter(served.into_iter().map(|(name, process)| app(name, &json!({}), &json!({ "serve": process }))).chain([stored]))
    };
    let environment = with(shop.routed(SERVE), &json!({ "place": [] }));
    shop.define(&apps("first", "64MiB"), &environment)?;
    shop.converge().await?;
    let before = web.components().await?;

    let opened = json!({ "ingress": { "entrances": { "machine": "machine:web", "addresses": [web.address()] } }, "routes": [{ "target": SERVE, "visibility": "private" }, { "target": SERVE }] });
    shop.define(&apps("first", "64MiB"), &with(environment.clone(), &opened))?;
    let opening = Plan::deserialize(shop.plan().await?)?;
    assert_eq!(opening.interruptions().get(&"machine:web/ingress".parse::<Address>()?), Some(&Interruption::Service), "the proxy stops before it opens another port");

    let limited = copy(&before, "limited")?.ok_or("the process with a memory limit does not run")?;
    let memory = async || -> Outcome<_> {
        let container = web.docker.api().inspect_container(limited, None).await?;
        Ok((container.host_config.and_then(|host| host.memory), container.state.and_then(|state| state.started_at).ok_or("the limited process never started")?))
    };
    let (_, started) = memory().await?;
    web.docker.api().update_container(limited, ContainerUpdateBody { memory: Some(96 * MIB), ..ContainerUpdateBody::default() }).await?;
    shop.define(&apps("second", "128MiB"), &environment)?;
    let plan = Plan::deserialize(shop.plan().await?)?;
    let limits = plan.differences(&"app:limited/process:serve".parse()?).into_iter().filter(|field| field.name == "HostConfig.Memory").collect::<Vec<_>>();
    let [declared, recorded, observed] = [128, 64, 96].map(|limit| Reading::Value(json!(limit * MIB)));
    assert_eq!(limits, [&Field { name: "HostConfig.Memory".to_owned(), declared, recorded, observed }], "the plan tells the edit from what an operator changed on the machine");
    assert_eq!(memory().await?, (Some(96 * MIB), started.clone()), "a plan changes nothing");

    let ((), events) = web.changes(shop.converge()).await?;
    let (after, interruptions) = (web.components().await?, plan.interruptions());
    let handed_over = ["web", "fixed", "stored", "limited"].map(|name| -> Outcome<_> {
        let (former, next) = copy(&before, name)?.zip(copy(&after, name)?).ok_or("a copy is missing")?;
        let interruption = interruptions.get(&format!("app:{name}/process:serve").parse::<Address>()?).copied();
        Ok((interruption, former == next, handover(&events, former, next).first().copied()))
    });
    let announced = handed_over.into_iter().collect::<Outcome<Vec<_>>>()?;
    let service = (Some(Interruption::Service), false, Some("die"));
    assert_eq!(
        announced,
        [(Some(Interruption::Connections), false, Some("start")), service, service, (Some(Interruption::None), true, None)],
        "what the plan announced, and what Docker did first: {events:?}"
    );
    assert_eq!(memory().await?, (Some(128 * MIB), started), "the declared limit arrives without a restart");
    assert_eq!(web.served("example.org").await?, "second");
    Ok(())
}

// --- [OPERATORS]

#[test]
fn an_operator_who_changes_who_may_log_in_always_gets_back_in() -> Outcome {
    with_office("operators", async |office| {
        let (shop, operator) = (office.shop, office.operator);
        office.define("first", &[operator, ELSEWHERE], &[OFFICE, WAREHOUSE])?;
        shop.converge().await?;
        office.define("first", &[operator], &[OFFICE])?;
        shop.converge().await?;
        assert_eq!((office.access().await?, office.differences().await?), (admitting(&[operator], true), Vec::new()), "a withdrawn operator and a withdrawn block leave nothing behind");

        let before = office.copy().await?;
        office.define("second", &[ELSEWHERE], &[OFFICE])?;
        let report = shop.apply().await?;
        let caller = shop.network.gateway().to_string();
        assert!(!report.failures.is_empty() && report.failures.iter().all(|failure| failure.contains("network:office") && failure.contains(&caller)), "{report:?}");
        assert_eq!(report.withheld, BTreeMap::new(), "{report:?}");
        assert_eq!(office.access().await?, admitting(&[operator, ELSEWHERE], true), "the rule this login came through stays beside the new one: {report:?}");
        assert_ne!(office.copy().await?, before, "the app waits for no rule: {report:?}");

        let theirs = office.admit_through_another_firewall(EVERY_CASE).await?;
        shop.converge().await?;
        assert_eq!(office.access().await?, admitting(&[ELSEWHERE, EVERY_CASE], true), "the former rule closes once another owner lets this login in");
        office.define("second", &[ELSEWHERE, operator], &[OFFICE])?;
        shop.converge().await?;
        assert_eq!(office.differences().await?, []);

        office.console.delete(["firewalls", &theirs]).await?;
        assert_eq!(office.access().await?, admitting(&[ELSEWHERE], false), "nobody but the other owner let this login in");
        let lost = office.differences().await?;
        assert_matches!(lost.as_slice(), [field] if field.is_drifted(), "{lost:?}");
        shop.converge().await?;
        assert_eq!(office.access().await?, admitting(&[ELSEWHERE, operator], true), "the next apply opens its own rule from a computer that is shut out");
        Ok(())
    })
}

#[test]
fn a_saved_plan_opens_ssh_for_an_operator_who_moved_and_goes_on_once_they_get_in() -> Outcome {
    const HOTEL: &str = "198.51.100.7/32";
    with_office("moved", async |office| {
        let (shop, provider, operator) = (office.shop, office.provider, office.operator);
        office.define("first", &[operator], &[OFFICE])?;
        shop.converge().await?;
        let before = office.copy().await?;
        office.define("second", &[operator, ELSEWHERE], &[OFFICE])?;
        shop.saved(&["plan", "production"]).await?;

        provider.sees_operator_at(HOTEL).await?;
        assert_eq!(office.access().await?, admitting(&[operator], false));
        provider.delays_rules();
        let opened = shop.replayed().await?;
        assert_matches!(ExitCode::try_from(opened.status), Ok(ExitCode::Unavailable | ExitCode::TempFail), "nobody gets in until the rule takes effect: {opened:?}");
        assert_eq!(office.access().await?, admitting(&[operator, ELSEWHERE], false), "{opened:?}");
        assert_eq!(office.copy().await?, before, "nothing but the rule changes until it takes effect: {opened:?}");
        provider.sees_operator_at(HOTEL).await?;
        let report = Report::read(&shop.replayed().await?)?;
        assert_matches!((report.failures.as_slice(), &report.release), ([], Some(_)), "{report:?}");
        assert_eq!((office.access().await?.1, office.copy().await? == before), (true, false), "the reviewed release runs behind the opening: {report:?}");
        Ok(())
    })
}

#[tokio::test]
async fn a_firewall_on_a_machine_closes_what_nobody_declared_and_never_a_route_or_a_login() -> Outcome {
    const SAVED: [&str; 2] = ["/etc/nftables.d/host-firewall.nft", "/root/host-firewall.nft"];
    const PROBE: &str = r#"for port in 22 8081 8443 9100; do (nc -z -w 2 "$0" "$port" && echo "$port") & done; wait"#;
    let shop = Deployment::start("firewall").await?;
    let ([web], operator) = (&shop.machines, format!("{}/32", shop.network.gateway()));
    let office = shop.network.subnet().subnets(25)?.next().ok_or("the network has no lower half")?.to_string();
    let networks = json!({ "networks": [{ "id": "network:office", "blocks": [office], "subnets": [{ "cidr": office, "machines": ["machine:web"] }] }] });
    let (_, [network, _]) = shop.network.place();
    let outside = format!("--ip={}", shop.network.subnet().hosts().nth(199).ok_or("the network has no spare address")?);
    let stranger = || -> Outcome<BTreeSet<String>> {
        let answering = docker(&["run", "--rm", &network, &outside, BUSYBOX, "sh", "-c", PROBE, &web.address().to_string()], "")?;
        Ok(answering.split_ascii_whitespace().map(str::to_owned).collect())
    };
    let unguarded = BTreeSet::from(["22", "9100"].map(str::to_owned));
    let (image, _) = BUSYBOX.split_once('@').ok_or("the image has no digest")?;
    let stray = "mkdir -p /www && printf stray > /www/index.html && exec httpd -f -p 8080 -h /www";
    web.exec(&["docker", "run", "--detach", "--restart=always", "--publish=9100:8080", image, "sh", "-c", stray])?;
    let apps = json!([app("web", &json!({}), &json!({ "serve": answering("page") }))]);
    let define = |guard: &Value| shop.define(&apps, &with(with(shop.routed(SERVE), &networks), guard));
    let guarded = |operator: &str| json!({ "machines": [with(web.declaration(), &json!({ "upkeep": { "firewall": true } }))], "operators": [operator] });
    let open = json!({});
    let visit = async || -> Outcome { Ok(web.served("example.org").await.map(drop)?) };
    let reached = async || (web.visit(9100, "stray.example.org").await.ok(), web.connect().await.is_ok());

    define(&open)?;
    shop.converge().await?;
    assert_eq!(reached().await, (Some("stray".to_owned()), true));
    assert_eq!(stranger()?, unguarded, "a machine without `upkeep.firewall` closes the ports of its private routes to other networks, and nothing else");
    define(&guarded(ELSEWHERE))?;
    web.exec(&["sh", "-ec", "mkdir -p /etc/ufw; echo ENABLED=yes > /etc/ufw/ufw.conf; install -m 755 /dev/null /usr/sbin/ufw"])?;
    let (plan, caller) = (Plan::deserialize(shop.plan().await?)?, shop.network.gateway().to_string());
    web.exec(&["rm", "/etc/ufw/ufw.conf", "/usr/sbin/ufw"])?;
    let is_named = [caller.as_str(), "ufw disable"].map(|reason| plan.failures.iter().any(|failure| failure.contains("machine:web") && failure.contains(reason)));
    assert_eq!(is_named, [true, true], "the plan names who the machine would shut out, and the firewall that already manages it: {plan:?}");
    let refused = shop.apply().await?;
    assert!(refused.failures.iter().any(|failure| failure.contains(&caller)), "nothing names the computer that its own rules would shut out: {refused:?}");
    assert_eq!(reached().await, (Some("stray".to_owned()), true), "rules that shut out who applies them change nothing: {refused:?}");
    define(&guarded(&operator))?;
    undisturbed(&visit, shop.converge()).await?;
    assert_eq!(reached().await, (None, true), "a port that no definition of this machine names is closed, and SSH answers an operator");
    assert_eq!(stranger()?, BTreeSet::new(), "somebody who is no operator and in none of its networks");
    web.reboot().await?;
    eventually(&visit).await?;
    assert_eq!(reached().await, (None, true), "the rules hold from the start of the machine on");
    assert_eq!(stranger()?, BTreeSet::new(), "the rules hold from the start of the machine on");

    let runtime = "machine:web/runtime".parse::<Address>()?;
    for (removal, changed) in
        [("nft delete table inet host-firewall", ["missingRules"].as_slice()), ("nft delete table inet host-firewall; rm /etc/nftables.d/host-firewall.nft", &["enabled", "policy"])]
    {
        web.exec(&["sh", "-ec", removal])?;
        assert_eq!(reached().await, (Some("stray".to_owned()), true), "after `{removal}`");
        let (plan, reason) = (Plan::deserialize(shop.plan().await?)?, Reason::Drifted(changed.iter().map(|field| format!("upkeep.firewall.{field}")).collect()));
        assert_eq!(plan.reasons(), BTreeMap::from([(&runtime, &reason)]), "after `{removal}`");
        undisturbed(&visit, shop.converge()).await?;
        assert_eq!(reached().await, (None, true), "`apply` puts the rules back after `{removal}`");
    }
    let [saved, moved] = SAVED;
    web.exec(&["mv", saved, moved])?;
    let plan = Plan::deserialize(shop.plan().await?)?;
    let is_unread = plan.drift.unread.iter().any(|unread| unread.address.as_ref() == Some(&runtime));
    assert_eq!((plan.reasons().get(&runtime), is_unread), (None, true), "rules whose owners nobody can read are no change: {plan:?}");
    web.exec(&["mv", moved, saved])?;

    define(&open)?;
    undisturbed(&visit, shop.converge()).await?;
    assert_eq!(reached().await, (Some("stray".to_owned()), true), "the machine has its former ports again");
    assert_eq!(stranger()?, unguarded, "the machine has its former ports again");
    Ok(())
}
