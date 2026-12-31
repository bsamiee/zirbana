use core::assert_matches;
use core::error::Error;
use core::net::{IpAddr, Ipv4Addr, SocketAddrV4};
use core::str::FromStr;
use std::collections::{BTreeMap, BTreeSet};
use std::io;

use futures::future::join_all;
use itertools::Itertools;
use rstest::rstest;
use serde::Deserialize;
use serde_json::{Map, Value, json};
use url::Url;
use zirbana::decoding::read;
use zirbana::network::Wireguard;
use zirbana::reference::Address;
use zirbana::route::Ingress;
use zirbana_accounts_tests::Outcome;
use zirbana_deployment::CallerPath;
use zirbana_deployment::state::work::Outputs;
use zirbana_docker_tests::{Endpoint, Network, Outage, docker};
use zirbana_placement::catalog::ServiceEngine;
use zirbana_provisioning::graph::Reason;
use zirbana_reachability::networks::{Reach, Route};
use zirbana_reachability::paths::Encryption;

use super::grants::{Consumer, DATABASE, ROWS, parameter};
use crate::support::checkout::with;
use crate::support::deployment::{Deployment, Plan, answering, app, eventually};
use crate::support::machines::{Machine, private_url};
use crate::support::{BUSYBOX, succeeded};

// --- [VALUES] --------------------------------------------------------------------------

const CALL: &str = "app:web/process:call";

const GRIND: &str = "app:mill/process:grind";

const ENOUGH: usize = 10;

// --- [TYPES] ---------------------------------------------------------------------------

// --- [SUPPLIERS]

struct Supplier {
    name: &'static str,
    network: Network,
    endpoints: BTreeMap<String, Endpoint>,
}

impl Supplier {
    fn of(name: &'static str, machines: &[&Machine]) -> io::Result<Self> {
        let network = Network::create()?;
        let endpoints = machines.iter().map(|machine| Ok((machine.name().to_owned(), network.join(&machine.system.container)?))).collect::<io::Result<_>>()?;
        Ok(Self { name, network, endpoints })
    }

    fn address(&self, machine: &Machine) -> Result<Ipv4Addr, String> {
        self.endpoints.get(machine.name()).map(|endpoint| endpoint.address).ok_or_else(|| format!("{} does not stand at {}", machine.name(), self.name))
    }

    fn declaration(&self, machines: &[&Machine]) -> Value {
        let subnet = self.network.subnet().to_string();
        json!({ "id": format!("network:{}", self.name), "blocks": [subnet], "subnets": [{ "cidr": subnet, "machines": identities(machines) }] })
    }
}

// --- [PACKETS]

#[derive(Deserialize)]
struct Ruleset {
    nftables: Vec<Object>,
}

#[derive(Deserialize)]
struct Object {
    counter: Option<Counter>,
}

#[derive(Deserialize)]
struct Counter {
    name: String,
    packets: u64,
}

// --- [CALLS]

#[derive(Debug, Clone, PartialEq, Eq)]
struct Answer {
    caller: Ipv4Addr,
    word: String,
    failures: u64,
}

impl FromStr for Answer {
    type Err = Box<dyn Error>;

    fn from_str(row: &str) -> Result<Self, Self::Err> {
        let [caller, word, failures] = row.split('|').collect_array().ok_or_else(|| format!("no answer of a worker: {row:?}"))?;
        Ok(Self { caller: caller.parse()?, word: word.to_owned(), failures: failures.parse()? })
    }
}

// --- [OPERATIONS] ----------------------------------------------------------------------

fn identities(machines: &[&Machine]) -> Vec<String> { machines.iter().map(|machine| format!("machine:{}", machine.name())).collect() }

fn paths(plan: &Value) -> Outcome<BTreeSet<(String, Option<IpAddr>, Encryption)>> {
    let imported = plan.get("imports").and_then(Value::as_object).into_iter().flat_map(Map::values).filter_map(|import| import.get("paths"));
    let listed = plan.get("paths").into_iter().chain(imported).map(serde_path_to_error::deserialize::<_, Vec<CallerPath<String>>>).collect::<Result<Vec<_>, _>>()?;
    let address = |route: Route<String>| route.to.filter(|_| route.reach() != Reach::Machine)?.address;
    Ok(listed.into_iter().flatten().map(|CallerPath { from, route, encryption, .. }| (from.to_string(), address(route), encryption)).collect())
}

fn path(from: &str, to: Ipv4Addr, encryption: Encryption) -> BTreeSet<(String, Option<IpAddr>, Encryption)> { [(format!("machine:{from}"), Some(to.into()), encryption)].into() }

// --- [PROGRAMS]

async fn copy(machine: &Machine, process: &str) -> Outcome<String> {
    let process = process.parse::<Address>()?;
    let running = machine.components().await?.into_iter().find(|(address, _)| process.contains(address));
    Ok(running.ok_or_else(|| format!("{process} does not run on {}", machine.name()))?.1)
}

async fn variable(machine: &Machine, process: &str, name: &str) -> Outcome<Url> { Ok(machine.exec(&["docker", "exec", &copy(machine, process).await?, "printenv", name])?.parse()?) }

async fn published(machine: &Machine, process: &str, address: Ipv4Addr) -> Outcome<SocketAddrV4> {
    let container = machine.docker.api().inspect_container(&copy(machine, process).await?, None).await?;
    let bindings = container.network_settings.and_then(|settings| settings.ports).unwrap_or_default().into_values().flatten().flatten().collect::<Vec<_>>();
    let binding = bindings.iter().find(|binding| binding.host_ip.as_deref().and_then(|ip| ip.parse().ok()) == Some(address));
    let port = binding.and_then(|binding| binding.host_port.as_deref()?.parse().ok());
    Ok(SocketAddrV4::new(address, port.ok_or_else(|| format!("{process} answers at {bindings:?}, and not at {address}"))?))
}

async fn word(machine: &Machine) -> Outcome<String> { Ok(machine.read(&copy(machine, GRIND).await?, "/www/index.html").await?.trim().to_owned()) }

// --- [MESH]

pub(super) fn mesh_address(machine: &Machine) -> Outcome<Ipv4Addr> {
    const SHOW: &str = r#"ip -oneline -4 address show dev "$(wg show interfaces)" | awk '{ sub("/.*", "", $4); print $4 }'"#;
    Ok(machine.exec(&["sh", "-ec", SHOW])?.parse()?)
}

fn count_packets(machine: &Machine, network: &Network) -> io::Result<()> {
    let (Wireguard { port, .. }, subnet, operator) = (Wireguard { .. }, network.subnet(), network.gateway());
    let rules = format!(
        r#"table inet crossing {{
            counter tunnelled {{ }}
            counter open {{ }}
            chain counted {{ udp sport {port} udp dport {port} counter name "tunnelled" return; counter name "open"; }}
            chain incoming {{ type filter hook prerouting priority -350; iifname != "lo" ip saddr {subnet} ip saddr != {operator} jump counted; }}
            chain outgoing {{ type filter hook postrouting priority 350; oifname != "lo" ip daddr {subnet} ip daddr != {operator} jump counted; }}
        }}"#
    );
    machine.system.exec(&["nft", "--file", "-"], &rules).map(drop)
}

fn counted_packets(machine: &Machine) -> Outcome<[u64; 2]> {
    let listed: Ruleset = read(machine.exec(&["nft", "--json", "list", "counters", "table", "inet", "crossing"])?.as_bytes())?;
    let packets = listed.nftables.into_iter().filter_map(|object| object.counter).map(|counter| (counter.name, counter.packets)).collect::<BTreeMap<_, _>>();
    Ok(["tunnelled", "open"].try_map(|name| packets.get(name).copied().ok_or_else(|| format!("no counter {name} in {packets:?}")))?)
}

// --- [ANSWERS]

async fn answers(database: &Machine) -> Outcome<Vec<Answer>> { database.query("web_db", "select host(caller), word, failures from answer order by number").await?.lines().map(str::parse).collect() }

async fn further_answers(database: &Machine, since: usize, callers: &[Ipv4Addr]) -> Outcome<Vec<Answer>> {
    let has_called = |answers: &[Answer], caller: &Ipv4Addr| answers.iter().filter(|answer| answer.caller == *caller).count() >= ENOUGH;
    let calling = eventually(async || {
        let answers = answers(database).await?.split_off(since);
        callers.iter().all(|caller| has_called(&answers, caller)).ok_or_else(|| format!("{callers:?} got too few answers: {answers:?}"))?;
        Ok(answers)
    });
    calling.await
}

fn heard(answers: &[Answer]) -> BTreeMap<Ipv4Addr, BTreeSet<(&str, u64)>> {
    answers.iter().map(|Answer { caller, word, failures }| (*caller, (word.as_str(), *failures))).into_grouping_map().collect::<BTreeSet<_>>().into_iter().collect()
}

// --- [FIXTURES] ------------------------------------------------------------------------

fn mill() -> Value {
    const SERVE: &str = "mkdir -p /www && cat /proc/sys/kernel/random/uuid >/www/index.html && exec httpd -f -p 8080 -h /www";
    app("mill", &json!({}), &json!({ "grind": with(answering("ground"), &json!({ "entry": ["sh", "-c", SERVE] })) }))
}

pub(super) fn mesh() -> Value { json!({ "wireguard.network": { "range": "10.77.0.0/24" } }) }

// --- [TESTS] ---------------------------------------------------------------------------

#[tokio::test]
async fn an_app_reaches_a_worker_and_a_database_at_another_supplier_through_wireguard_alone_and_a_removed_machine_reaches_neither() -> Outcome {
    const TABLE: &str = r#"psql "$ZIRBANA_DB_URL" -X --set=ON_ERROR_STOP=1 -c "create table if not exists answer (
        number bigint generated always as identity, word text not null, failures integer not null, caller inet not null default inet_client_addr())""#;
    const CALLS: &str = r#"export PGCONNECT_TIMEOUT=2 failures=0 address=${ZIRBANA_MILL_URL#*://}
        address=${address%/}
        while :; do
            word=$(timeout 2 bash -c 'exec 3<>"/dev/tcp/${0%:*}/${0##*:}" && printf "GET / HTTP/1.0\r\n\r\n" >&3 && tail -n 1 <&3' "$address") &&
                psql "$ZIRBANA_DB_URL" -Xqc "insert into answer (word, failures) values ('$word', $failures)" && failures=0 || failures=$((failures + 1))
            sleep 0.1
        done"#;
    const ASK: &str = r#"image=$1 worker=$2 public=$3 proxy=$4 database=$5
        ask() {
            place=$1 && shift
            answer=$(timeout 8 "$@" 2>/dev/null) && echo "$place|$answer"
        }
        page() { ask "$1" curl --fail --silent "http://$2/"; }
        rows() { ask "$1" docker run --rm --network=host --env=PGCONNECT_TIMEOUT=6 --entrypoint=psql "$image" "$2" -XAtqc 'select word from answer limit 1'; }
        page 'worker over the mesh' "$worker" &
        page 'worker over the open network' "$public:${worker#*:}" &
        page 'worker through its own proxy' "127.0.0.1:$proxy" &
        rows 'database over the mesh' "$database" &
        rows 'database over the open network' "${database/"${worker%:*}"/"$public"}" &
        ask 'SSH over the open network' bash -c 'read -r banner <"/dev/tcp/$0/22" && echo "${banner%%-*}"' "$public" &
        wait"#;
    const KEEP: &str = r#"interface=$(wg show interfaces)
        wg showconf "$interface" >/root/mesh.conf
        ip -oneline -4 address show dev "$interface" | awk '{ print $2, $4 }' >/root/mesh.address"#;
    const REJOIN: &str = r#"read -r interface address </root/mesh.address
        ! ip link show dev "$interface" >/dev/null 2>&1 || ip link delete dev "$interface"
        ip link add dev "$interface" type wireguard
        wg setconf "$interface" /root/mesh.conf
        ip address add "$address" dev "$interface"
        ip link set dev "$interface" mtu 1280 up"#;
    const WALK_AROUND: &str = r#"read -r interface _ </root/mesh.address
        ip link delete dev "$interface"
        ip route add "$1" via "$2""#;
    let shop = Deployment::over(Network::public()?, "paths", ["front", "leaving", "data"]).await?;
    let [front, leaving, data] = &shop.machines;
    let [north, south] = [Supplier::of("north", &[front, leaving])?, Supplier::of("south", &[data])?];
    let postgres = ServiceEngine::Postgres.image().to_string();
    let processes = json!({
        "migrate": { "entry": ["sh", "-c", TABLE], "run": "release" },
        "call": { "entry": ["sh", "-c", CALLS], "keep": { "stop": { "signal": "KILL" } } }
    });
    let web = json!({ "id": "app:web", "source": { "image": { "reference": postgres } }, "resources": { "db": { "postgres": {} }, "mill": { "process": GRIND } }, "processes": processes });
    let define = |callers: &[&Machine]| {
        let environment = json!({
            "machines": callers.iter().chain([&data]).map(|machine| machine.declaration()).collect::<Vec<_>>(),
            "networks": [north.declaration(callers), south.declaration(&[data])],
            "mesh": mesh(),
            "instances": [{ "id": "instance:rows", "service": "postgres", "serves": ["app:web"] }],
            "place": [
                { "workload": CALL, "on": identities(callers), "replicas": "each" },
                { "workload": "app:web/process:migrate", "on": "machine:front" },
                { "workload": GRIND, "on": "machine:data" },
                { "workload": "instance:rows", "on": "machine:data" }
            ]
        });
        shop.define(&json!([web, mill()]), &environment)
    };
    define(&[front, leaving])?;
    shop.converge().await?;

    let [at_front, at_leaving, at_data] = [front, leaving, data].try_map(mesh_address)?;
    let ground = word(data).await?;
    let every_call = |callers: &[Ipv4Addr]| callers.iter().map(|caller| (*caller, BTreeSet::from([(ground.as_str(), 0)]))).collect::<BTreeMap<_, _>>();
    further_answers(data, 0, &[at_front, at_leaving]).await?;
    count_packets(data, &shop.network)?;
    let begun = answers(data).await?.len();
    let calls = further_answers(data, begun, &[at_front, at_leaving]).await?;
    assert_eq!(heard(&calls), every_call(&[at_front, at_leaving]), "each copy calls from its address in the mesh, and none of its calls fails");
    let [tunnelled, open] = counted_packets(data)?;
    assert!(tunnelled >= u64::try_from(calls.len())? && open == 0, "{tunnelled} packets of WireGuard and {open} others crossed between the suppliers for {} calls", calls.len());
    assert_eq!(paths(&shop.plan().await?)?, &path("front", at_data, Encryption::Mesh) | &path("leaving", at_data, Encryption::Mesh), "what the plan says of the way to the worker and the database");

    let (worker, database) = (published(data, GRIND, at_data).await?, variable(leaving, CALL, "ZIRBANA_DB_URL").await?);
    assert_eq!(database.host_str(), Some(at_data.to_string().as_str()), "the address of the database that the app was given");
    let proxy = variable(leaving, CALL, "ZIRBANA_MILL_URL").await?.port_or_known_default().ok_or("the address of the worker has no port")?;
    let image = leaving.exec(&["docker", "inspect", "--format", "{{.Image}}", &copy(leaving, CALL).await?])?;
    let questions = [image, worker.to_string(), data.address().to_string(), proxy.to_string(), database.to_string()];
    let reached = || -> Outcome<BTreeMap<String, String>> {
        let answered = leaving.exec(&[&["bash", "-c", ASK, "bash"], questions.each_ref().map(String::as_str).as_slice()].concat())?;
        answered.lines().map(|line| Ok(line.split_once('|').map(|(place, answer)| (place.to_owned(), answer.to_owned())).ok_or_else(|| format!("no answer: {line:?}"))?)).collect()
    };
    let expected = |places: &[(&str, &str)]| places.iter().map(|(place, answer)| ((*place).to_owned(), (*answer).to_owned())).collect::<BTreeMap<_, _>>();
    let outside = ("SSH over the open network", "SSH");
    let member = expected(&[("worker over the mesh", ground.as_str()), ("worker through its own proxy", &ground), ("database over the mesh", &ground), outside]);
    assert_eq!(reached()?, member, "what the machine reaches as a member, where nothing but SSH answers at a public address");
    assert!(counted_packets(data)?[1] > 0, "the counters see what crosses in the clear");
    leaving.exec(&["sh", "-ec", KEEP])?;
    leaving.exec(&["sh", "-ec", REJOIN])?;
    assert_eq!(reached()?, member, "an interface somebody builds from the keys of the machine works while it is a member");

    define(&[front])?;
    shop.converge().await?;
    let removed = answers(data).await?.len();
    assert_eq!(reached()?, expected(&[outside]), "as the removal left the machine");
    leaving.exec(&["sh", "-ec", REJOIN])?;
    assert_eq!(reached()?, expected(&[outside]), "with the keys, addresses and logins it had");
    leaving.exec(&["sh", "-ec", WALK_AROUND, "sh", &at_data.to_string(), &data.address().to_string()])?;
    assert_eq!(reached()?, expected(&[outside]), "with a route to the mesh over the open network");
    let later = further_answers(data, removed, &[at_front]).await?;
    assert_eq!(heard(&later), every_call(&[at_front]), "the machine that stays goes on, and the removed one gets no further row in");
    let throughout = answers(data).await?.split_off(begun).into_iter().filter(|answer| answer.caller == at_front).collect::<Vec<_>>();
    assert_eq!(heard(&throughout), every_call(&[at_front]), "no call of the machine that stays failed during the removal");
    Ok(())
}

#[tokio::test]
async fn a_machine_that_is_off_hears_of_a_removal_once_it_is_back() -> Outcome {
    const KEY: &str = r#"wg show "$(wg show interfaces)" public-key"#;
    const PEERS: &str = r#"wg show "$(wg show interfaces)" peers"#;
    const CALLERS: &str = r#"nft list table inet host-firewall | sed -n "s/.*ip saddr \([0-9.]*\) udp dport $0 accept.*/\1/p""#;
    let shop = Deployment::over(Network::public()?, "away", ["front", "leaving", "data"]).await?;
    let [front, leaving, data] = &shop.machines;
    let define = |members: &[&Machine]| {
        let guarded = |machine: &&Machine| with(machine.declaration(), &json!({ "upkeep": { "firewall": machine.name() == front.name() } }));
        let subnet = shop.network.subnet().to_string();
        let environment = json!({
            "machines": members.iter().map(guarded).collect::<Vec<_>>(),
            "operators": [format!("{}/32", shop.network.gateway())],
            "networks": [{ "id": "network:office", "blocks": [subnet], "subnets": [{ "cidr": subnet, "machines": identities(members) }] }],
            "mesh": mesh()
        });
        shop.define(&json!([]), &environment)
    };
    let listed = |machine: &Machine, script: &str| -> Outcome<BTreeSet<String>> {
        let Wireguard { port, .. } = Wireguard { .. };
        Ok(machine.exec(&["sh", "-ec", script, &port.to_string()])?.lines().map(str::to_owned).collect())
    };
    let change = async |words: &[&str]| succeeded(shop.engine(&[["machine"].as_slice(), words].concat()).output().await?);
    define(&[front, leaving, data])?;
    shop.converge().await?;
    let [at_front, at_leaving, at_data] = [front, leaving, data].try_map(|machine| listed(machine, KEY))?;
    let both = &at_front | &at_leaving;
    assert_eq!((listed(data, PEERS)?, listed(front, PEERS)?), (both.clone(), &at_leaving | &at_data));
    assert_eq!(listed(front, CALLERS)?, [leaving, data].map(|machine| machine.address().to_string()).into(), "the managed firewall opens the port to the other members");

    docker(&["update", "--restart=no", &data.system.container], "")?;
    change(&["drain", "production", "machine:data", "--off"]).await?;
    eventually(async || Ok((!data.system.is_running()?).ok_or("the engine did not shut down a machine without a supplier")?)).await?;
    define(&[front, data])?;
    shop.converge().await?;
    assert_eq!((listed(front, PEERS)?, listed(front, CALLERS)?), (at_data, [data.address().to_string()].into()), "the member that runs was told at once");
    data.reboot().await?;
    eventually(async || Ok((listed(data, PEERS)? == both).ok_or("the machine that was off does not hold the peers it had")?)).await?;
    change(&["return", "production", "machine:data"]).await?;
    assert_eq!(listed(data, PEERS)?, at_front, "it hears of the removal before it serves again");
    Ok(())
}

#[tokio::test]
async fn a_member_that_does_not_answer_keeps_its_former_range_on_record_until_it_is_told() -> Outcome {
    let shop = Deployment::over(Network::public()?, "ranges", ["front", "data"]).await?;
    let [front, data] = &shop.machines;
    let define = |range: &str| shop.define(&json!([]), &json!({ "networks": shop.networks(), "mesh": { "wireguard.network": { "range": range } } }));
    let recorded = async || -> Outcome<BTreeMap<String, BTreeSet<String>>> {
        let state = shop.state().await?;
        let joined = state.records.iter().filter_map(|(address, record)| match &record.current.as_ref()?.outcome.as_ref()?.result.as_ref().ok()?.values {
            Outputs::Membership(joined) => Some((address.root().to_string(), joined.membership.ranges.iter().map(ToString::to_string).collect())),
            _ => None,
        });
        Ok(joined.collect())
    };
    let ranges = |at_front: &[&str], at_data: &[&str]| {
        let members = [("machine:front", at_front), ("machine:data", at_data)];
        members.map(|(machine, ranges)| (machine.to_owned(), ranges.iter().map(ToString::to_string).collect::<BTreeSet<_>>())).into_iter().collect::<BTreeMap<_, _>>()
    };
    let [former, next] = ["10.77.0.0/24", "10.78.0.0/24"];
    define(former)?;
    shop.converge().await?;
    assert_eq!(recorded().await?, ranges(&[former], &[former]));

    let outage = data.interrupt(Outage::Freeze).await?;
    define(next)?;
    let partial = shop.apply().await?.whole();
    assert_eq!((partial.is_err(), recorded().await?), (true, ranges(&[former, next], &[former])), "the member that was told stays in the range of the silent one: {partial:?}");
    outage.end().await?;
    shop.converge().await?;
    assert_eq!(recorded().await?, ranges(&[next], &[next]));
    let [at_front, at_data] = [front, data].try_map(mesh_address)?;
    let within = |address: Ipv4Addr| address.octets().starts_with(&[10, 78, 0]);
    assert_eq!([at_front, at_data].map(within), [true, true], "one address for each machine: {at_front} and {at_data}");
    Ok(())
}

#[tokio::test]
async fn one_database_server_answers_its_mesh_and_with_tls_a_backend_that_reaches_it_over_an_open_network() -> Outcome {
    const HOLD: &str = "app:studio/process:hold";
    const SESSION: &str = "select ssl, host(client_addr) from pg_stat_ssl join pg_stat_activity using (pid) where pid = pg_backend_pid()";
    let studio = Deployment::over(Network::public()?, "one-server", ["front", "data", "desk"]).await?;
    let [front, data, desk] = &studio.machines;
    let [north, south] = [Supplier::of("north", &[front])?, Supplier::of("south", &[data, desk])?];
    let consumer = Consumer::new(&studio, desk, json!({ "machines": [desk.declaration()], "networks": [south.declaration(&[desk])] }), ROWS, "desk")?;
    let hold = json!({ "hold": { "entry": ["sleep", "infinity"], "keep": { "stop": { "signal": "KILL" } } } });
    let postgres = json!({ "source": { "image": { "reference": ServiceEngine::Postgres.image().to_string() } } });
    let environment = json!({
        "machines": [front.declaration(), data.declaration()],
        "networks": [north.declaration(&[front]), south.declaration(&[data])],
        "mesh": mesh(),
        "instances": [{ "id": "instance:rows", "service": "postgres", "serves": ["app:studio"] }],
        "place": [{ "workload": HOLD, "on": "machine:front" }, { "workload": "instance:rows", "on": "machine:data" }],
        "grants": [{ "from": DATABASE, "to": [consumer.environment()] }]
    });
    studio.define(&json!([with(app("studio", &json!({ "db": { "postgres": {} } }), &hold), &postgres)]), &environment)?;
    studio.converge().await?;
    consumer.review().await?;
    consumer.apply().await?;
    studio.converge().await?;
    consumer.converge().await?;
    studio.converge().await?;

    let (meshed, lent) = (variable(front, HOLD, "ZIRBANA_DB_URL").await?, consumer.url().await?);
    let session = front.exec(&["docker", "exec", &copy(front, HOLD).await?, "psql", meshed.as_str(), "-XAtc", SESSION])?;
    let [at_front, at_data] = [front, data].try_map(mesh_address)?;
    assert_eq!((meshed.host_str(), session), (Some(at_data.to_string().as_str()), format!("f|{at_front}")), "the app in the mesh, which encrypts by itself");
    let (server, caller) = (south.address(data)?, south.address(desk)?);
    let given = (lent.host_str(), parameter(&lent, "sslmode"), consumer.ask(&lent, SESSION).await?);
    assert_eq!(given, (Some(server.to_string().as_str()), Some("verify-full".to_owned()), vec![format!("t|{caller}")]), "the app outside the mesh, which trusts the authority of the environment");

    assert_eq!(paths(&studio.plan().await?)?, path("front", at_data, Encryption::Mesh));
    let plan = succeeded(consumer.engine(&["plan", "--json", "production"]).output().await?)?;
    assert_eq!(paths(&read(plan.as_bytes())?)?, path("desk", server, Encryption::Tls), "the way that no network encrypts, and the server does");
    Ok(())
}

#[tokio::test]
async fn a_worker_moves_to_a_second_supplier_behind_a_firewall_while_its_app_goes_on_calling_it() -> Outcome {
    const CALLS: &str = r#"while :; do
            word=$(wget -q -T 2 -O - "$ZIRBANA_MILL_URL" 2>/dev/null) || word=nobody
            echo "$word" >>/journal/answers
            sleep 0.05
        done"#;
    const VISIT: &str = r#"page=$(curl --silent --max-time 5 "http://$0/") && echo "0 $page" || echo "$?""#;
    const DIAL: &str = r#"nc -z -w 2 "$0" "$1" && echo open || echo closed"#;
    let shop = Deployment::over(Network::public()?, "second", ["front", "near", "far"]).await?;
    let [front, near, far] = &shop.machines;
    let [north, south] = [Supplier::of("north", &[front, near])?, Supplier::of("south", &[far])?];
    let call = json!({ "call": { "entry": ["sh", "-c", CALLS], "mounts": { "/journal": "volume:journal" }, "keep": { "stop": { "signal": "KILL" } } } });
    let apps = json!([app("web", &json!({ "mill": { "process": GRIND } }), &call), mill()]);
    let define = |worker: &Machine, joined: &Value| {
        let environment = json!({
            "machines": [front.declaration(), near.declaration(), with(far.declaration(), &json!({ "upkeep": { "firewall": true } }))],
            "operators": [format!("{}/32", shop.network.gateway())],
            "networks": [north.declaration(&[front, near]), south.declaration(&[far])],
            "volumes": [{ "id": "volume:journal" }],
            "place": [{ "workload": CALL, "on": "machine:front" }, { "workload": GRIND, "on": format!("machine:{}", worker.name()) }]
        });
        shop.define(&apps, &with(environment, joined))
    };
    let journal = async || -> Outcome<Vec<String>> { Ok(front.read(&copy(front, CALL).await?, "/journal/answers").await?.lines().map(str::to_owned).collect()) };
    let hears = async |word: &str| eventually(async || Ok((journal().await?.last().map(String::as_str) == Some(word)).ok_or_else(|| format!("the app does not hear {word}"))?)).await;
    let visited = |socket: SocketAddrV4| front.exec(&["bash", "-c", VISIT, &socket.to_string()]);
    define(near, &json!({}))?;
    shop.converge().await?;

    let (former, at_near) = (word(near).await?, north.address(near)?);
    let (socket, address) = (published(near, GRIND, at_near).await?, variable(front, CALL, "ZIRBANA_MILL_URL").await?);
    hears(&former).await?;
    assert_eq!(visited(socket)?, format!("0 {former}"), "the copy answers at its own address too");
    let stranger = || -> Outcome<String> {
        let (_, [network, address]) = north.network.place();
        Ok(docker(&["run", "--rm", &network, &address, BUSYBOX, "sh", "-c", DIAL, &socket.ip().to_string(), &socket.port().to_string()], "")?.trim().to_owned())
    };
    let before = stranger()?;
    near.exec(&["nft", "delete", "table", "inet", "host-firewall"])?;
    let (plan, runtime, reason) = (Plan::deserialize(shop.plan().await?)?, "machine:near/runtime".parse::<Address>()?, Reason::Drifted(["upkeep.firewall.missingRules".to_owned()].into()));
    assert_eq!((before.as_str(), stranger()?.as_str(), plan.reasons()), ("closed", "open", BTreeMap::from([(&runtime, &reason)])), "somebody removed the rules of the copy");
    shop.converge().await?;
    assert_eq!(stranger()?, "closed", "`apply` puts them back");
    let (unencrypted, begun) = (shop.plan().await?, journal().await?.len());

    define(far, &json!({ "mesh": mesh() }))?;
    shop.converge().await?;
    let next = word(far).await?;
    hears(&next).await?;
    let turns = journal().await?.split_off(begun).into_iter().dedup().collect::<Vec<_>>();
    assert_eq!(turns, [former, next], "each call was answered, first by the former copy and then by the next one");
    assert_matches!(visited(socket)?.as_str(), "7" | "28", "nothing answers at the former address, or its machine drops the packet");
    assert_eq!(variable(front, CALL, "ZIRBANA_MILL_URL").await?, address, "a move changes no address of the app");

    let encrypted = shop.plan().await?;
    let open_ways = |plan: &Value| {
        let notes = plan.get("notes").and_then(Value::as_array).into_iter().flatten();
        notes.filter(|note| note.get("kind").and_then(Value::as_str) == Some("unencryptedPath")).cloned().collect::<Vec<_>>()
    };
    let open = json!({ "kind": "unencryptedPath", "from": "machine:front", "to": "machine:near", "servers": [GRIND], "remedy": "declaration" });
    assert_eq!([paths(&unencrypted)?, paths(&encrypted)?], [path("front", at_near, Encryption::None), path("front", mesh_address(far)?, Encryption::Mesh)]);
    assert_eq!([&unencrypted, &encrypted].map(open_ways), [vec![open], Vec::new()], "a mesh would close the open way");
    Ok(())
}

#[tokio::test]
async fn a_renamed_worker_leaves_no_port_open_and_its_namesake_has_rules_of_its_own() -> Outcome {
    const RULED: &str = r"nft list tables | grep -q host-firewall || exit 0
        nft list table inet host-firewall | sed -n 's/.* tcp dport \([0-9]*\) .*/\1/p'";
    let shop = Deployment::over(Network::public()?, "renamed", ["front", "near"]).await?;
    let [front, near] = &shop.machines;
    let north = Supplier::of("north", &[front, near])?;
    let at_near = north.address(near)?;
    let grind = |app: &str| format!("app:{app}/process:grind");
    let define = |workers: &[(&str, Option<&str>)]| {
        let called = workers.iter().map(|(name, _)| ((*name).to_owned(), json!({ "process": grind(name) }))).collect::<Value>();
        let web = app("web", &called, &json!({ "call": { "entry": ["sleep", "infinity"], "keep": { "stop": { "signal": "KILL" } } } }));
        let workers = workers.iter().map(|(name, former)| {
            let place = json!({ "workload": grind(name), "on": "machine:near" });
            (with(app(name, &json!({}), &json!({ "grind": answering("ground") })), &json!({ "aliases": former.as_slice() })), place)
        });
        let (apps, places) = workers.chain([(web, json!({ "workload": CALL, "on": "machine:front" }))]).unzip::<_, _, Vec<_>, Vec<_>>();
        shop.define(&json!(apps), &json!({ "networks": [north.declaration(&[front, near])], "place": places }))
    };
    for (workers, situation) in [
        ([("mill", None)].as_slice(), "before the rename"),
        (&[("press", Some("app:mill"))], "after the rename"),
        (&[("press", None), ("mill", None)], "beside a new worker under the former name"),
        (&[("mill", None)], "once the renamed worker has left"),
    ] {
        define(workers)?;
        shop.converge().await?;
        let ruled = near.exec(&["sh", "-ec", RULED])?.lines().map(str::parse).collect::<Result<BTreeSet<u16>, _>>()?;
        let running = join_all(workers.iter().map(async |(name, _)| published(near, &grind(name), at_near).await.map(|address| address.port()))).await;
        assert_eq!(ruled, running.into_iter().collect::<Outcome<BTreeSet<_>>>()?, "{situation}");
    }
    define(&[])?;
    shop.converge().await?;
    assert_eq!(near.exec(&["sh", "-ec", RULED])?, "", "nobody calls this machine any more");
    Ok(())
}

#[rstest]
#[case::beside_an_open_host(false)]
#[case::behind_a_managed_firewall(true)]
#[tokio::test]
async fn a_machine_that_is_alone_serves_its_private_route_to_its_network(#[case] is_guarded: bool) -> Outcome {
    let shop = Deployment::over(Network::public()?, "alone", ["web", "desk"]).await?;
    let [web, desk] = &shop.machines;
    let north = Supplier::of("north", &[web, desk])?;
    let environment = json!({
        "machines": [with(web.declaration(), &json!({ "upkeep": { "firewall": is_guarded } }))],
        "operators": [format!("{}/32", shop.network.gateway())],
        "networks": [north.declaration(&[web])],
        "zone": { "externalZone": { "id": "zone:example.org" } },
        "ingress": { "entrances": "machine:web" },
        "routes": [{ "target": GRIND, "visibility": "private" }],
        "place": [{ "workload": GRIND, "on": "machine:web" }]
    });
    shop.define(&json!([mill()]), &environment)?;
    shop.converge().await?;
    let place = format!("example.org:{}:{}", Ingress::PRIVATE_HTTPS_PORT, north.address(web)?);
    let page = desk.exec(&["curl", "--fail", "--silent", "--insecure", "--max-time", "5", "--resolve", &place, &private_url("example.org", "/")])?;
    assert_eq!(page.trim(), word(web).await?, "a neighbor in the network of the machine gets the page");
    Ok(())
}
