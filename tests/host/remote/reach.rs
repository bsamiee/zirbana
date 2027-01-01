use core::assert_matches;
use core::future::pending;
use core::net::Ipv4Addr;
use core::time::Duration;
use std::collections::{BTreeMap, BTreeSet};
use std::io;
use std::sync::{Arc, nonpoison::Mutex};

use futures::future::{FutureExt, join_all};
use http::StatusCode;
use itertools::{Itertools, izip};
use rustix::process::Signal;
use serde_json::{Value, json};
use sysexits::ExitCode;
use tokio::io::{AsyncReadExt, AsyncWriteExt};
use tokio::net::{TcpListener, TcpStream};
use tokio::runtime::Runtime;
use tokio::time::timeout;
use zirbana::reference::Address;
use zirbana::route::Ingress;
use zirbana_accounts::digitalocean::network_tag;
use zirbana_accounts_tests::{Cloud, Objects, Outcome, Shelf, reply};
use zirbana_declarations::{App, Environment, Exposure, Process, Property, Ready, Upkeep, app, digitalocean, environment, external_zone, image, ingress, output, place, route, subnet, vpc};
use zirbana_deployment::inspection::Certificates;
use zirbana_docker::containers::events::Action;
use zirbana_docker_tests::{Network, SystemContainer, docker, events_during};
use zirbana_provisioning::graph::{Interruption, Reason};
use zirbana_reachability::rules::overlap;

use super::paths::mesh;
use crate::support::deployment::{Deployment, Plan};
use crate::support::fixtures::{eventually, undisturbed};
use crate::support::machines::{private_url, unblocked};
use crate::support::programs::{kill_on_stop, site, unrouted};
use crate::support::{BUSYBOX, Invocation, Report, WITHIN};

// --- [VALUES] --------------------------------------------------------------------------

pub(super) const CURL: &str = "quay.io/curl/curl:8.24.0@sha256:7e4453d5b75226300a567e6b7b865d8c0da503d1550bbf5cd57849d69c8d9d4c";

const ELSEWHERE: &str = "198.51.100.0/24";

// --- [TYPES] ---------------------------------------------------------------------------

struct Provider {
    account: Arc<Shelf>,
    droplet: SystemContainer,
    operator: Mutex<Option<String>>,
}

impl Provider {
    const DROPLET: &str = "droplets/1";
    const THEIRS: &str = "firewalls/theirs";

    fn ssh_sources(&self) -> Option<BTreeSet<String>> {
        let listed = |object: &Value, place: &str| object.pointer(place).and_then(Value::as_array).cloned().unwrap_or_default();
        self.account.change(|objects| {
            let droplet = objects.get(Self::DROPLET)?;
            let tags = listed(droplet, "/tags");
            let guards = |firewall: &&Value| listed(firewall, "/droplet_ids").contains(&droplet["id"]) || listed(firewall, "/tags").iter().any(|tag| tags.contains(tag));
            let guarding = objects.rows("firewalls").map(|(_, firewall)| firewall).filter(guards).collect_vec();
            let rules = guarding.iter().flat_map(|firewall| listed(firewall, "/inbound_rules")).filter(|rule| rule["protocol"] == "tcp" && (rule["ports"] == "22" || rule["ports"] == "0"));
            (!guarding.is_empty()).then(|| rules.flat_map(|rule| listed(&rule, "/sources/addresses")).filter_map(|source| Some(source.as_str()?.to_owned())).collect())
        })
    }

    async fn sees_operator_at(&self, address: Option<&str>) -> io::Result<()> {
        *self.operator.lock() = address.map(str::to_owned);
        self.enforce().await
    }

    async fn change(&self, change: impl FnOnce(&mut Objects)) -> io::Result<()> {
        self.account.change(change);
        self.enforce().await
    }

    async fn enforce(&self) -> io::Result<()> {
        const CLEAR: &str = "add table inet provider\ndelete table inet provider\n";
        const CLOSED: &str = "table inet provider { chain input { type filter hook input priority -10; tcp dport 22 ct state new drop; }; }\n";
        self.account.change(|objects| {
            let joined = objects.rows("vpcs").next().map(|(_, network)| json!({ "vpc_uuid": network["id"] }));
            if let Some(joined) = joined {
                objects.edit(Self::DROPLET, &joined);
            }
        });
        let Some(operator) = self.operator.lock().clone() else { return Ok(()) };
        let admits = |source: &String| source.parse().is_ok_and(|source| operator.parse().is_ok_and(|operator| overlap(&source, &operator)));
        let is_open = self.ssh_sources().is_none_or(|sources| sources.iter().any(admits));
        let (droplet, rules) = (self.droplet.clone(), if is_open { CLEAR.to_owned() } else { [CLEAR, CLOSED].concat() });
        unblocked(move || droplet.exec(&["nft", "--file", "-"], &rules).map(drop)).await
    }
}

// --- [OPERATIONS] ----------------------------------------------------------------------

fn process(app: &str) -> String { format!("app:{app}/process:web") }

// --- [FIXTURES] ------------------------------------------------------------------------

fn visiting(name: &str) -> App {
    const VISIT: &str = r#"unset CURL_CA_BUNDLE; until curl --silent --show-error --fail --max-time 5 "$PAGE"; do sleep 1; done; echo; exec sleep infinity"#;
    app(name, image(CURL)).processes("web", Process::new().entry(["sh", "-c", VISIT]).env("PAGE", output("route:example.org", Property::Url)).keep(kill_on_stop()))
}

// --- [TESTS] ---------------------------------------------------------------------------

// --- [ROUTES]

#[tokio::test]
async fn a_private_route_is_refused_while_nobody_reaches_it_and_answers_over_a_mesh_alone() -> Outcome {
    let shop = Deployment::over(Network::public()?, "mesh", ["web", "desk"]).await?;
    let ([web, desk], page) = (&shop.machines, site("site", "page"));
    let callers = [(visiting("beside"), web), (visiting("elsewhere"), desk)];
    let placed = callers.iter().map(|(caller, machine)| place(caller).on(*machine)).chain([place(&page).on(web)]);
    let apart = shop.production().zone(external_zone("example.org")).ingress(ingress(web)).routes(route(&page).exposure(Exposure::private())).place(placed);
    let routed = |production: Environment| shop.backend().apps(callers.iter().map(|(caller, _)| caller).chain([&page])).environments(production);
    shop.declare(&routed(apart.clone()))?;
    let addresses = |plan: &Plan| plan.exposures.values().flat_map(|exposure| exposure.private.iter().copied()).collect_vec();
    let plan = shop.review().await?;
    assert_matches!((addresses(&plan).as_slice(), plan.failures.as_slice()), ([], [refusal]) if refusal.contains("example.org"), "nobody could reach the route");

    shop.declare(&routed(apart.mesh(mesh())))?;
    assert_eq!(shop.review().await?.failures, Vec::<String>::new(), "the machines join the mesh in the apply that opens the route");
    shop.converge().await?;
    let exposed = addresses(&shop.review().await?);
    let [address] = exposed.as_slice() else { return Err(format!("expected one private address of the route: {exposed:?}").into()) };
    let place = format!("example.org:{}:{address}", Ingress::PRIVATE_HTTPS_PORT);
    let Certificates { certificates } = shop.answer(&["state", "authority", "production"]).await?;
    desk.place("/root/authority.pem", certificates).await?;
    let visit = ["curl", "--silent", "--show-error", "--fail", "--cacert", "/root/authority.pem", "--max-time", "5", "--resolve", &place, &private_url("example.org", "/")];
    assert_eq!(desk.exec(&visit)?, "page", "a member of the mesh");
    for (caller, machine) in &callers {
        let running = machine.copy(caller.select("web").address()).await?;
        let visited = eventually(async || {
            let printed = machine.exec(&["sh", "-c", r#"docker logs "$0" 2>&1"#, &running])?;
            printed.ends_with("page").ok_or_else(|| format!("{} got no page: {printed}", caller.address()).into())
        });
        visited.await?;
    }
    assert_matches!(web.served("example.org").await, Err(error) if error.is_connect(), "the route answers at the public address of its machine");
    Ok(())
}

#[tokio::test]
async fn a_plan_announces_an_interruption_exactly_where_the_old_copy_stops_first() -> Outcome {
    const WITH_A_VOLUME: &str = "public.ecr.aws/docker/library/registry:3@sha256:b16f50434f3fc0f545c4b340b166b0d80f229c027859729bff1407396d006586";
    const APPS: [&str; 4] = ["site", "fixed", "stored", "limited"];
    let shop = Deployment::start("interruptions").await?;
    let [web] = &shop.machines;
    let running = |word: &str, memory: &str, production: Environment| {
        let sh = |line: &str| Process::new().entry(["sh", "-c", &format!("echo {word}; exec {line}")]);
        let apps = [
            site("site", word),
            app("fixed", image(BUSYBOX)).processes("web", sh("httpd -f -p 18080").port(18_080).keep(kill_on_stop().ready(Ready::tcp(18_080)))),
            app("stored", image(WITH_A_VOLUME)).processes("web", sh("sleep infinity").keep(kill_on_stop())),
            app("limited", image(BUSYBOX)).processes("web", Process::new().entry(["sleep", "infinity"]).memory(memory).keep(kill_on_stop())),
        ];
        shop.backend().apps(apps).environments(production)
    };
    let page = site("site", "first");
    let private = shop.with_entrance(web).routes(route(&page).exposure(Exposure::private()));
    let copies = async || join_all(APPS.map(async |app| web.copy(process(app)).await)).await.into_iter().collect::<Outcome<Vec<_>>>();
    shop.deploy(&running("first", "64MiB", private.clone())).await?;
    let before = copies().await?;

    shop.declare(&running("first", "64MiB", private.clone().ingress(ingress(web.entrance())).routes(route(&page))))?;
    assert_eq!(shop.review().await?.interruptions().get(&"machine:web/ingress".parse::<Address>()?), Some(&Interruption::Service), "the proxy stops before it opens another port");

    shop.declare(&running("second", "128MiB", private))?;
    let plan = shop.review().await?;
    let (converged, events) = events_during(&web.docker, shop.converge()).await?;
    converged?;
    let (after, interruptions) = (copies().await?, plan.interruptions());
    let handed_over = izip!(APPS, &before, &after).map(|(app, former, next)| {
        let turn = events.iter().find_map(|event| match event.action {
            Action::Exited { .. } if event.id == *former => Some("stops"),
            Action::Started if event.id == *next => Some("starts"),
            _ => None,
        });
        Outcome::Ok((interruptions.get(&process(app).parse::<Address>()?).copied(), turn))
    });
    let expected = [(Some(Interruption::Connections), Some("starts")), (Some(Interruption::Service), Some("stops")), (Some(Interruption::Service), Some("stops")), (Some(Interruption::None), None)];
    assert_eq!(handed_over.collect::<Outcome<Vec<_>>>()?, expected, "what the plan announced, and what Docker did first: {events:?}");
    let limited = web.docker.api().inspect_container(&web.copy(process("limited")).await?, None).await?;
    assert_eq!((after.last(), limited.host_config.and_then(|host| host.memory)), (before.last(), Some(128 << 20)), "the declared limit arrives in the container that runs");
    assert_eq!(web.served("example.org").await?, "second");
    Ok(())
}

// --- [OPERATORS]

#[test]
fn an_operator_who_changes_who_may_log_in_or_moves_always_gets_back_in() -> Outcome {
    const OFFICE: &str = "192.168.40.0/24";
    const WAREHOUSE: &str = "192.168.42.0/24";
    const EVERY_CASE: &str = "10.0.0.0/8";
    const HOTEL: &str = "198.51.100.7/32";
    let systems = Runtime::new()?;
    let shop = systems.block_on(Deployment::start("operators"))?;
    let ([web], caller, office) = (&shop.machines, shop.network.gateway().to_string(), "network:office/ingress".parse::<Address>()?);
    let (address, operator) = (web.address(), format!("{caller}/32"));
    let account = Shelf::digitalocean(move |objects| objects.stock(Provider::DROPLET, &json!({ "networks": { "v4": [{ "ip_address": address, "type": "public" }], "v6": [] } })));
    let provider = Arc::new(Provider { account: account.into(), droplet: web.system.clone(), operator: Mutex::new(Some(operator.clone())) });
    let enforcing = Arc::clone(&provider);
    let cloud = Arc::clone(&provider.account).interposed(usize::MAX, move |account, request| {
        let provider = Arc::clone(&enforcing);
        let enforced = async move {
            let answer = account.answer(request.clone()).await;
            provider.enforce().await.map_or_else(|error| reply(StatusCode::INTERNAL_SERVER_ERROR, error.to_string()), |()| answer)
        };
        account.writes(request).then(|| enforced.boxed())
    });
    shop.supplied(cloud.in_real_time(), "DIGITALOCEAN_TOKEN", async |_| {
        let droplet = web.supplied(digitalocean::droplet("s-1vcpu-1gb").region("nyc3")).existing("1");
        let admitting = |word: &str, operators: &[&str], blocks: &[&str]| {
            let network = vpc("office", blocks.iter().copied()).provider(digitalocean::vpc("nyc3")).operators(operators.iter().copied()).subnets(subnet(OFFICE).machines(&droplet));
            shop.backend().apps(unrouted("site", word)).environments(environment("production").machines(&droplet).networks(network))
        };
        let copy = async || web.newest(&process("site")).await;
        let admitted = |operators: &[&str]| operators.iter().chain([&OFFICE]).map(ToString::to_string).collect::<BTreeSet<_>>();
        let access = async || {
            let login = timeout(Duration::from_secs(5), web.connect()).await;
            (provider.ssh_sources().unwrap_or_default(), matches!(login, Ok(Ok(_))))
        };
        let differences = async || Outcome::Ok(shop.review().await?.differences(&office).into_iter().cloned().collect_vec());
        shop.deploy(&admitting("first", &[&operator, ELSEWHERE], &[OFFICE, WAREHOUSE])).await?;
        shop.deploy(&admitting("first", &[&operator], &[OFFICE])).await?;
        assert_eq!((access().await, differences().await?), ((admitted(&[&operator]), true), Vec::new()), "a withdrawn operator and a withdrawn block leave nothing behind");

        let before = copy().await?;
        shop.declare(&admitting("second", &[ELSEWHERE], &[OFFICE]))?;
        let report = shop.apply().await?;
        assert!(!report.failures().is_empty() && report.failures().iter().all(|failure| failure.contains("network:office") && failure.contains(&caller)), "{report:?}");
        assert_eq!(report.withheld(), BTreeSet::new(), "{report:?}");
        assert_eq!(access().await, (admitted(&[&operator, ELSEWHERE]), true), "the rule this login came through stays beside the new one: {report:?}");
        assert_ne!(copy().await?, before, "the app waits for no rule: {report:?}");

        let admitted_beside = |objects: &mut Objects| {
            let tags = objects.rows("vpcs").filter_map(|(_, network)| network["id"].as_str()).map(network_tag).collect_vec();
            objects.stock(Provider::THEIRS, &json!({ "name": "theirs", "tags": tags, "inbound_rules": [{ "protocol": "tcp", "ports": "22", "sources": { "addresses": [EVERY_CASE] } }] }));
        };
        provider.change(admitted_beside).await?;
        shop.converge().await?;
        assert_eq!(access().await, (admitted(&[ELSEWHERE, EVERY_CASE]), true), "the former rule closes once another owner lets this login in");
        shop.deploy(&admitting("second", &[ELSEWHERE, &operator], &[OFFICE])).await?;
        assert_eq!(differences().await?, []);

        provider.change(|objects| drop(objects.remove(Provider::THEIRS))).await?;
        assert_eq!(access().await, (admitted(&[ELSEWHERE]), false), "nobody but the other owner let this login in");
        let lost = differences().await?;
        assert_matches!(lost.as_slice(), [field] if field.is_drifted(), "{lost:?}");
        shop.converge().await?;
        assert_eq!(access().await, (admitted(&[ELSEWHERE, &operator]), true), "the next apply opens its own rule from a computer that is shut out");

        shop.deploy(&admitting("second", &[&operator], &[OFFICE])).await?;
        let before = copy().await?;
        shop.declare(&admitting("third", &[&operator, ELSEWHERE], &[OFFICE]))?;
        shop.saved(&["plan", "production"]).await?;
        provider.sees_operator_at(Some(HOTEL)).await?;
        assert_eq!(access().await, (admitted(&[&operator]), false));
        provider.sees_operator_at(None).await?;
        let opened = shop.replayed().await?;
        assert_matches!(ExitCode::try_from(opened.status), Ok(ExitCode::Unavailable | ExitCode::TempFail), "nobody gets in until the rule takes effect: {opened:?}");
        assert_eq!((access().await, copy().await?), ((admitted(&[&operator, ELSEWHERE]), false), before.clone()), "nothing but the rule changes until it takes effect: {opened:?}");
        provider.sees_operator_at(Some(HOTEL)).await?;
        let report = Report::read(&shop.replayed().await?)?;
        assert_matches!((report.failures().as_slice(), &report.outcome.release), ([], Some(_)), "{report:?}");
        assert_eq!((access().await.1, copy().await? == before), (true, false), "the reviewed release runs behind the opening: {report:?}");
        Ok(())
    })
}

#[tokio::test]
async fn an_interrupted_plan_ends_its_remote_command_before_it_exits() -> Outcome {
    const WAITING: &str = "#!/bin/bash
exec 3<>/dev/tcp/ADDRESS
trap 'echo >&3; read -r release <&3; touch /run/ended; exit' TERM
echo >&3
read -r input <&3
";
    let shop = Deployment::start("interrupted").await?;
    let [web] = &shop.machines;
    shop.declare(&shop.backend().environments(shop.production()))?;
    let listener = TcpListener::bind((Ipv4Addr::LOCALHOST, 0)).await?;
    let published = web.publish(listener.local_addr()?).await?;
    let command = WAITING.replace("ADDRESS", &published.address.to_string().replace(':', "/"));
    web.system.exec(&["install", "-m755", "/dev/stdin", "/usr/local/bin/ip"], &command)?;
    let mut planning = shop.engine(&["plan", "production"]).start()?;
    let (mut remote, _) = planning.until(listener.accept()).await??;
    planning.until(remote.read_u8()).await??;
    planning.signal(Signal::INT)?;
    planning.until(remote.read_u8()).await??;
    let early = timeout(Duration::from_millis(500), planning.until(pending::<!>())).await;
    assert_matches!(early, Err(_), "the engine exited while its remote command was handling TERM");
    remote.shutdown().await?;
    let stopped = planning.ended(WITHIN).await?;
    web.exec(&["test", "-e", "/run/ended"])?;
    assert_eq!(ExitCode::try_from(stopped.status), Ok(ExitCode::TempFail), "{stopped:?}");
    Ok(())
}

#[tokio::test]
async fn a_firewall_on_a_machine_closes_what_nobody_declared_and_never_a_route_or_a_login() -> Outcome {
    const PROBE: &str = r#"for port in 22 8081 8443 9100; do (nc -z -w 2 "$0" "$port" && echo "$port") & done; wait"#;
    const STRAY: &str = "mkdir -p /www && printf stray > /www/index.html && exec httpd -f -p 8080 -h /www";
    let (shop, page, runtime) = (Deployment::start("firewall").await?, site("site", "page"), "machine:web/runtime".parse::<Address>()?);
    let ([web], caller) = (&shop.machines, shop.network.gateway().to_string());
    let office = shop.network.subnet().subnets(25)?.next().ok_or("the network has no lower half")?.to_string();
    let (_, [network, _]) = shop.network.place();
    let probed = |host: usize| -> Outcome<BTreeSet<String>> {
        let from = format!("--ip={}", shop.network.subnet().hosts().nth(host).ok_or("the network has no such address")?);
        let answering = docker(&["run", "--rm", &network, &from, BUSYBOX, "sh", "-c", PROBE, &web.address().to_string()], "")?;
        Ok(answering.split_ascii_whitespace().map(str::to_owned).collect())
    };
    let (stranger, neighbor) = (|| probed(199), || Outcome::Ok(probed(99)?.is_superset(&["8081", "8443"].map(str::to_owned).into())));
    let unguarded = BTreeSet::from(["22", "9100"].map(str::to_owned));
    let (image, _) = BUSYBOX.split_once('@').ok_or("the image has no digest")?;
    web.exec(&["docker", "run", "--detach", "--restart=always", "--publish=9100:8080", image, "sh", "-c", STRAY])?;
    let routed = |production: Environment| {
        let production = production.networks(vpc("office", office.as_str()).subnets(subnet(office.as_str()).machines(web))).zone(external_zone("example.org")).ingress(ingress(web));
        shop.backend().apps(&page).environments(production.routes(route(&page).exposure(Exposure::private())).place(place(&page).on(web).replicas(2)))
    };
    let guarded = |operator: &str| environment("production").machines(web.handle().upkeep(Upkeep::new().firewall(true))).operators(operator);
    let visit = async || -> Outcome { Ok(web.served("example.org").await.map(drop)?) };
    let reached = async || {
        let stray = timeout(Duration::from_secs(5), TcpStream::connect((web.address(), 9100))).await;
        (matches!(stray, Ok(Ok(_))), web.connect().await.is_ok())
    };

    shop.deploy(&routed(shop.production())).await?;
    assert_eq!((reached().await, neighbor()?), ((true, true), true));
    assert_eq!(stranger()?, unguarded, "a machine without `upkeep.firewall` closes the ports of its private routes to other networks, and nothing else");
    shop.declare(&routed(guarded(ELSEWHERE)))?;
    web.exec(&["sh", "-ec", "mkdir -p /etc/ufw; echo ENABLED=yes > /etc/ufw/ufw.conf; install -m 755 /dev/null /usr/sbin/ufw"])?;
    let plan = shop.review().await?;
    web.exec(&["rm", "/etc/ufw/ufw.conf", "/usr/sbin/ufw"])?;
    let is_named = [caller.as_str(), "ufw disable"].map(|reason| plan.failures.iter().any(|failure| failure.contains("machine:web") && failure.contains(reason)));
    assert_eq!(is_named, [true, true], "the plan names who the machine would shut out, and the firewall that already manages it: {plan:?}");
    let refused = shop.apply().await?;
    assert!(refused.failures().iter().any(|failure| failure.contains(&caller)), "nothing names the computer that its own rules would shut out: {refused:?}");
    assert_eq!(reached().await, (true, true), "rules that shut out who applies them change nothing: {refused:?}");
    undisturbed(&visit, shop.deploy(&routed(guarded(&format!("{caller}/32"))))).await?;
    assert_eq!(reached().await, (false, true), "a port that no definition names is closed, and SSH answers an operator");
    assert_eq!((stranger()?, neighbor()?), (BTreeSet::new(), true), "somebody who is no operator and in none of its networks, and somebody in its network");

    web.exec(&["nft", "delete", "table", "inet", "host-firewall"])?;
    let (plan, reason) = (shop.review().await?, Reason::Drifted(["upkeep.firewall.missingRules".to_owned()].into()));
    assert_eq!((reached().await, plan.reasons()), ((true, true), BTreeMap::from([(&runtime, &reason)])), "somebody removed the rules");
    undisturbed(&visit, shop.converge()).await?;
    assert_eq!(reached().await, (false, true), "`apply` puts the rules back");
    let [saved, moved] = ["/etc/nftables.d/host-firewall.nft", "/root/host-firewall.nft"];
    web.exec(&["mv", saved, moved])?;
    let plan = shop.review().await?;
    let is_unread = plan.drift.unread.iter().any(|unread| unread.address.as_ref() == Some(&runtime));
    assert_eq!((plan.reasons().get(&runtime), is_unread), (None, true), "rules whose owners nobody can read are no change: {plan:?}");
    web.exec(&["mv", moved, saved])?;

    undisturbed(&visit, shop.deploy(&routed(shop.production()))).await?;
    assert_eq!((reached().await, stranger()?), ((true, true), unguarded), "the machine has its former ports again");
    Ok(())
}
