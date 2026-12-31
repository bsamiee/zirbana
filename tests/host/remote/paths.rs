use core::assert_matches;
use core::net::{IpAddr, Ipv4Addr, SocketAddrV4};
use core::num::NonZero;
use std::collections::{BTreeMap, BTreeSet};
use std::io;

use futures::future::join_all;
use itertools::Itertools;
use url::Url;
use zirbana::network::Wireguard;
use zirbana::reference::{Address, Segment};
use zirbana_accounts_tests::Outcome;
use zirbana_declarations::{Environment, Process, ProcessRun, Ready, Replicas, ResourceKind, Upkeep, app, environment, grant, granted, image, instance, override_, place, postgres, volume, wireguard};
use zirbana_deployment::CallerPath;
use zirbana_deployment::plan::drift;
use zirbana_deployment::plan::notes::{Note, Remedy};
use zirbana_docker_tests::{Network, docker};
use zirbana_placement::catalog::ServiceEngine;
use zirbana_postgres::installation::PORT;
use zirbana_provisioning::graph::Reason;
use zirbana_reachability::paths::Encryption;

use crate::support::deployment::{Deployment, private_network};
use crate::support::fixtures::{eventually, settles};
use crate::support::machines::Machine;
use crate::support::programs::{client, idle, kill_on_stop, site};
use crate::support::{BUSYBOX, Invocation};

// --- [VALUES] --------------------------------------------------------------------------

const CALL: &str = "app:web/process:call";

const GRIND: &str = "app:mill/process:web";

const HTTP: NonZero<u16> = NonZero::new(8080).unwrap();

// --- [OPERATIONS] ----------------------------------------------------------------------

fn ways<'plan, H: 'plan>(paths: impl IntoIterator<Item = &'plan CallerPath<H>>) -> BTreeSet<(String, IpAddr, Encryption)> {
    paths.into_iter().filter_map(|path| Some((path.from.to_string(), path.route.to?.address?, path.encryption))).collect()
}

fn way(from: &Machine, to: Ipv4Addr, encryption: Encryption) -> BTreeSet<(String, IpAddr, Encryption)> { [(format!("machine:{}", from.name()), to.into(), encryption)].into() }

pub(super) async fn published(machine: &Machine, program: &str, port: NonZero<u16>, address: Ipv4Addr) -> Outcome<SocketAddrV4> {
    let bindings = machine.exec(&["docker", "port", &machine.copy(program).await?, &format!("{port}/tcp")])?;
    let socket = bindings.lines().filter_map(|binding| binding.parse::<SocketAddrV4>().ok()).find(|socket| *socket.ip() == address);
    Ok(socket.ok_or_else(|| format!("{program} answers at {bindings}, and not at {address}"))?)
}

// --- [MESH]

fn mesh_addresses(machine: &Machine) -> Outcome<BTreeSet<Ipv4Addr>> {
    const SHOW: &str = r#"ip -oneline -4 address show dev "$(wg show interfaces)" | awk '{ sub("/.*", "", $4); print $4 }'"#;
    Ok(machine.exec(&["sh", "-ec", SHOW])?.lines().map(str::parse).collect::<Result<_, _>>()?)
}

pub(super) fn mesh_address(machine: &Machine) -> Outcome<Ipv4Addr> {
    mesh_addresses(machine)?.into_iter().exactly_one().map_err(|addresses| format!("{} has {:?} in its mesh", machine.name(), addresses.collect_vec()).into())
}

// --- [FIXTURES] ------------------------------------------------------------------------

pub(super) fn mesh() -> wireguard::Network { wireguard::network().range("10.77.0.0/24") }

// --- [TESTS] ---------------------------------------------------------------------------

#[tokio::test]
async fn an_app_reaches_a_worker_and_a_database_at_another_supplier_through_wireguard_alone_and_a_removed_machine_reaches_neither() -> Outcome {
    const TABLE: &str = r#"psql "$ZIRBANA_DB_URL" -X --set=ON_ERROR_STOP=1 -c "create table if not exists answer (
        word text not null, failures integer not null, caller inet not null default inet_client_addr(), at timestamptz not null default clock_timestamp())""#;
    const CALLS: &str = r#"export PGCONNECT_TIMEOUT=2 failures=0 address=${ZIRBANA_MILL_URL#*://}
        address=${address%/}
        while :; do
            word=$(timeout 2 bash -c 'exec 3<>"/dev/tcp/${0%:*}/${0##*:}" && printf "GET / HTTP/1.0\r\n\r\n" >&3 && tail -n 1 <&3' "$address") &&
                psql "$ZIRBANA_DB_URL" -Xqc "insert into answer (word, failures) values ('$word', $failures)" && failures=0 || failures=$((failures + 1))
            sleep 0.1
        done"#;
    const HEARD: &str = "select host(caller), string_agg(distinct word || ' ' || failures, ', '), count(*) >= 10 and max(at) > clock_timestamp() - interval '5 s'
        from answer group by caller order by caller";
    const OPEN: &str = "nft list counter inet crossing open | awk '/packets/ { print $2 }'";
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
    let ([front, leaving, data], [north, south]) = (&shop.machines, [Network::create()?, Network::create()?]);
    let _joined = [north.join(&front.system.container)?, north.join(&leaving.system.container)?, south.join(&data.system.container)?];
    let (mill, sh) = (site("mill", "ground"), |script| Process::new().entry(["sh", "-c", script]));
    let web = client("web", ServiceEngine::Postgres)
        .resources("db", postgres())
        .resources("mill", &mill)
        .processes("migrate", sh(TABLE).run(ProcessRun::release()))
        .processes("call", sh(CALLS).keep(kill_on_stop()));
    let rows = instance(ResourceKind::Postgres, "rows").serves(&web);
    let calling = |callers: &[&Machine]| {
        let placed = [place(web.select("call")).on(callers.iter().copied()).replicas(Replicas::each()), place(web.select("migrate")).on(front), place(&mill).on(data), place(&rows).on(data)];
        let networks = [private_network("north", &north, callers.iter().copied()), private_network("south", &south, [data])];
        let production = environment("production").machines(callers.iter().copied()).machines(data).networks(networks).mesh(mesh());
        shop.backend().apps([&web, &mill]).environments(production.instances(&rows).place(placed))
    };
    shop.deploy(&calling(&[front, leaving])).await?;

    let [at_front, at_leaving, at_data] = [front, leaving, data].try_map(mesh_address)?;
    let ask = async |question: &str| data.query("web_db", question).await;
    let heard = async |callers: &[Ipv4Addr], subject: &str| settles(async || ask(HEARD).await, callers.iter().sorted().map(|caller| format!("{caller}|ground 0|t")).join("\n"), subject).await;
    settles(async || ask("select count(distinct caller) from answer").await, "2", "the machines that ever got an answer").await?;
    let (Wireguard { port, .. }, subnet, operator) = (Wireguard { .. }, shop.network.subnet(), shop.network.gateway());
    let counting = format!(
        r#"table inet crossing {{
            counter open {{ }}
            chain incoming {{ type filter hook prerouting priority -350; udp dport {port} accept; iifname != "lo" ip saddr {subnet} ip saddr != {operator} counter name "open"; }}
        }}"#
    );
    data.system.exec(&["nft", "--file", "-"], &counting)?;
    ask("delete from answer").await?;
    heard(&[at_front, at_leaving], "each copy calls from its address in the mesh, and none of its calls fails").await?;
    let open = || data.exec(&["sh", "-c", OPEN]);
    assert_eq!(open()?, "0", "packets that crossed between the suppliers outside WireGuard");

    let ports = [published(data, GRIND, HTTP, at_data).await?.port(), published(data, "instance:rows", PORT, at_data).await?.port()];
    let [meshed, public] = [at_data, data.address()].map(|address| ports.map(|port| SocketAddrV4::new(address, port)));
    let ssh = [SocketAddrV4::new(data.address(), 22)];
    let reached = || [meshed.as_slice(), &public, &ssh].concat().into_iter().filter(|address| leaving.reaches(address)).collect_vec();
    let member = [meshed.as_slice(), &ssh].concat();
    assert_eq!(reached(), member, "what the machine reaches as a member, where nothing but SSH answers at a public address");
    assert_ne!(open()?, "0", "the counter sees what crosses in the clear");
    leaving.exec(&["sh", "-ec", KEEP])?;
    leaving.exec(&["sh", "-ec", REJOIN])?;
    assert_eq!(reached(), member, "an interface somebody builds from the keys of the machine works while it is a member");

    shop.deploy(&calling(&[front])).await?;
    ask(&format!("delete from answer where caller = '{at_leaving}'")).await?;
    let attempts = [("as the removal left the machine", None), ("with the keys and addresses it had", Some(REJOIN)), ("with a route to the mesh over the open network", Some(WALK_AROUND))];
    for (situation, attempt) in attempts {
        attempt.iter().try_for_each(|script| leaving.exec(&["sh", "-ec", script, "sh", &at_data.to_string(), &data.address().to_string()]).map(drop))?;
        assert_eq!(reached(), ssh, "{situation}");
    }
    heard(&[at_front], "the machine that stays goes on without a failed call since the beginning, and the removed one gets no further row in").await
}

#[tokio::test]
async fn a_machine_that_is_off_hears_of_a_removal_and_of_another_range_once_it_is_back() -> Outcome {
    const KEY: &str = r#"wg show "$(wg show interfaces)" public-key"#;
    const PEERS: &str = r#"wg show "$(wg show interfaces)" peers"#;
    const CALLERS: &str = r#"nft list table inet host-firewall | sed -n "s/.*ip saddr \([0-9.]*\) udp dport $0 accept.*/\1/p""#;
    let shop = Deployment::over(Network::public()?, "away", ["front", "leaving", "data"]).await?;
    let [front, leaving, data] = &shop.machines;
    let meshed = |members: &[&Machine], mesh: wireguard::Network| {
        let guarded = members.iter().map(|machine| machine.handle().upkeep(Upkeep::new().firewall(machine.name() == front.name())));
        let production = environment("production").machines(guarded).operators(format!("{}/32", shop.network.gateway())).networks(shop.office_of(members.iter().copied()));
        shop.backend().environments(production.mesh(mesh))
    };
    let listed = |machine: &Machine, script: &str| -> io::Result<BTreeSet<String>> {
        let Wireguard { port, .. } = Wireguard { .. };
        Ok(machine.exec(&["sh", "-ec", script, &port.to_string()])?.lines().map(str::to_owned).collect())
    };
    let ranges = |machine: &Machine| -> Outcome<BTreeSet<u8>> { Ok(mesh_addresses(machine)?.into_iter().map(|address| address.octets()[1]).collect()) };
    shop.deploy(&meshed(&[front, leaving, data], mesh())).await?;
    let [at_front, at_leaving, at_data] = [front, leaving, data].try_map(|machine| listed(machine, KEY))?;
    let both = &at_front | &at_leaving;
    assert_eq!((listed(data, PEERS)?, listed(front, PEERS)?), (both.clone(), &at_leaving | &at_data));
    assert_eq!(listed(front, CALLERS)?, [leaving, data].map(|machine| machine.address().to_string()).into(), "the managed firewall opens the port to the other members");

    docker(&["update", "--restart=no", &data.system.container], "")?;
    shop.engine(&["machine", "drain", "production", "machine:data", "--off"]).text().await?;
    settles(async || Ok(data.system.is_running()?), false, "a machine without a supplier that the engine shuts down").await?;
    shop.deploy(&meshed(&[front, data], mesh())).await?;
    assert_eq!((listed(front, PEERS)?, listed(front, CALLERS)?), (at_data, [data.address().to_string()].into()), "the member that runs was told at once");
    shop.declare(&meshed(&[front, data], mesh().range("10.78.0.0/24")))?;
    let widened = shop.apply().await?;
    assert_eq!(ranges(front)?, [77, 78].into(), "the member that was told stays in the range of the one that is off: {widened:?}");
    data.reboot().await?;
    eventually(async || Ok((listed(data, PEERS)? == both).ok_or("the machine that was off does not hold the peers it had")?)).await?;
    shop.engine(&["machine", "return", "production", "machine:data"]).text().await?;
    assert_eq!(listed(data, PEERS)?, at_front, "it hears of the removal before it serves again");
    shop.converge().await?;
    assert_eq!([ranges(front)?, ranges(data)?], [[78].into(), [78].into()], "both leave the former range once each of them knows the next one");
    Ok(())
}

#[tokio::test]
async fn one_database_server_answers_its_mesh_and_with_tls_a_backend_that_reaches_it_over_an_open_network() -> Outcome {
    const URL: &str = "$ZIRBANA_DB_URL";
    const SESSION: &str = "select ssl, host(client_addr) from pg_stat_ssl join pg_stat_activity using (pid) where pid = pg_backend_pid()";
    let studio = Deployment::over(Network::public()?, "one-server", ["front", "data", "desk"]).await?;
    let ([front, data, desk], [north, south]) = (&studio.machines, [Network::create()?, Network::create()?]);
    let [_front, server, peer] = [north.join(&front.system.container)?, south.join(&data.system.container)?, south.join(&desk.system.container)?];
    let (borrower, db) = (studio.beside(desk, "desk")?, postgres());
    let [owner, caller] = ["studio", "shop"].map(|name| client(name, ServiceEngine::Postgres).resources("db", &db).processes("call", idle()));
    let rows = instance(ResourceKind::Postgres, "rows").serves(&owner);
    let networks = [private_network("north", &north, [front]), private_network("south", &south, [data])];
    let production = environment("production").machines([front, data]).networks(networks).mesh(mesh()).instances(&rows);
    let production = production.place([place(&owner).on(front), place(&rows).on(data)]).grants(grant(owner.select(&db), borrower.environment()));
    studio.deploy(&studio.backend().apps(&owner).environments(production)).await?;
    let borrowing = |[contract]: &[String; 1]| {
        let production = borrower.production().networks(private_network("south", &south, [desk])).overrides(override_(&caller).resources("db", granted::database(contract)));
        borrower.backend().apps(&caller).environments(production)
    };
    borrower.obtains(&studio, [studio.lends(owner.select(&db).address()?)], borrowing).await?;
    studio.converge().await?;

    let [holding, calling] = [&owner, &caller].map(|app| app.select("call").address());
    let [meshed, lent] = [front.inside(&holding, "printenv ZIRBANA_DB_URL").await?, borrower.docker.inside(&calling, "printenv ZIRBANA_DB_URL").await?].try_map(|url| Url::parse(&url))?;
    let [at_front, at_data] = [front, data].try_map(mesh_address)?;
    assert_eq!(
        (meshed.host_str(), front.psql(&holding, URL, SESSION).await?),
        (Some("rows-pgbouncer"), format!("f|{at_front}")),
        "the PgBouncer beside the app, whose way to the server the mesh encrypts"
    );
    let is_verified = lent.query_pairs().any(|parameter| parameter == ("sslmode".into(), "verify-full".into()));
    let given = (lent.host_str(), is_verified, borrower.docker.psql(&calling, URL, SESSION).await?);
    assert_eq!(given, (Some(server.address.to_string().as_str()), true, format!("t|{}", peer.address)), "the app outside the mesh, which trusts the authority of the environment");
    let unencrypted = borrower.docker.psql(&calling, &lent.as_str().replace("verify-full", "disable"), "select 1").await;
    assert_matches!(unencrypted, Err(refused) if refused.to_string().contains("no encryption"), "the server answers the app outside the mesh without TLS");

    assert_eq!(ways(&studio.review().await?.paths), way(front, at_data, Encryption::Mesh));
    let plan = borrower.review().await?;
    let imported = plan.imports.values().flat_map(|import| &import.paths);
    assert_eq!(&ways(&plan.paths) | &ways(imported), way(desk, server.address, Encryption::Tls), "the way that no network encrypts, and the server does");
    Ok(())
}

#[tokio::test]
async fn a_program_calls_a_worker_at_one_address_while_it_is_released_grows_and_moves_also_to_a_second_supplier_behind_a_firewall() -> Outcome {
    const CALLS: &str = r#"while :; do
        word=$(wget -qO- -T 2 "$ZIRBANA_MILL_URL" 2>&1) || word="failed: $word"
        echo "$word" >>/journal/answers
        sleep 0.05
    done"#;
    let shop = Deployment::over(Network::public()?, "second", ["front", "near", "far"]).await?;
    let ([front, near, far], [north, south]) = (&shop.machines, [Network::create()?, Network::create()?]);
    let [_front, at_near, _far] = [north.join(&front.system.container)?, north.join(&near.system.container)?, south.join(&far.system.container)?];
    let journal = volume("journal");
    let calling = Process::new().entry(["sh", "-c", CALLS]).mounts("/journal", &journal).keep(kill_on_stop());
    let hosts = [front.handle(), near.handle(), far.handle().upkeep(Upkeep::new().firewall(true))];
    let networks = [private_network("north", &north, [front, near]), private_network("south", &south, [far])];
    let network = environment("production").machines(hosts).operators(format!("{}/32", shop.network.gateway())).networks(networks).volumes(&journal);
    let served = |word: &str, workers: &[&Machine], network: &Environment| {
        let mill = site("mill", word);
        let web = app("web", image(BUSYBOX)).resources("mill", &mill).processes("call", calling.clone());
        let placed = [place(&web).on(front), place(&mill).on(workers.iter().copied()).replicas(Replicas::each())];
        shop.backend().apps([&web, &mill]).environments(network.clone().place(placed))
    };
    let answers = async || -> Outcome<Vec<String>> { Ok(front.inside(CALL, "cat /journal/answers").await?.lines().map(str::to_owned).collect()) };
    let hears = async |word: &str| {
        let last = async || {
            let last = answers().await?.pop();
            Ok((last.as_deref() == Some(word)).ok_or_else(|| format!("the program got {last:?} last, in place of {word:?}"))?)
        };
        eventually(last).await
    };
    shop.deploy(&served("first", &[near], &network)).await?;
    hears("first").await?;
    let (program, address, begun) = (front.copy(CALL).await?, front.inside(CALL, "printenv ZIRBANA_MILL_URL").await?, answers().await?.len());

    for (step, word, workers) in
        [("a release with a copy on each machine", "second", [front, near].as_slice()), ("a move to the machine of the program", "third", &[front]), ("a move away from it", "fourth", &[near])]
    {
        shop.deploy(&served(word, workers, &network)).await?;
        hears(word).await.map_err(|error| format!("after {step}: {error}"))?;
        assert_eq!(front.copy(CALL).await?, program, "the program starts again after {step}, so its address changed");
    }
    let heard = answers().await?.into_iter().skip(begun).collect::<BTreeSet<_>>();
    assert_eq!(heard, ["first", "second", "third", "fourth"].map(str::to_owned).into(), "what the calls got from the first release until somebody deletes their route");

    // --- [CHANGES_OF_SOMEBODY]

    let (_, proxy) = front.components().await?.into_iter().find(|(address, _)| matches!(address.root(), Segment::Instance(_))).ok_or("no proxy runs beside the program")?;
    front.run(&proxy, &["sh", "-c", "rm /etc/traefik/dynamic/app_mill.*"]).await?;
    let changed = GRIND.parse::<Address>()?.child(Segment::Ingress);
    let is_named = |report: &drift::Report| {
        let mut routes = report.differences.get(&changed).into_iter().flatten().filter(|field| field.is_drifted());
        routes.any(|field| field.subject.as_deref().is_some_and(|subject| subject.starts_with("machine:front/services/")))
    };
    let drifting = eventually(async || {
        let report = shop.drift().await?;
        is_named(&report).ok_or_else(|| format!("nobody names the route that is gone: {report}").into())
    });
    drifting.await?;
    shop.converge().await?;
    hears("fourth").await.map_err(|error| format!("after an apply put the route back: {error}"))?;
    let restored = answers().await?.len();

    let socket = published(near, GRIND, HTTP, at_near.address).await?;
    assert!(front.reaches(socket), "the copy does not answer at its own address");
    let (_, [stranger, at]) = north.place();
    let admits = || docker(&["run", "--rm", &stranger, &at, BUSYBOX, "nc", "-z", "-w", "2", &socket.ip().to_string(), &socket.port().to_string()], "").is_ok();
    let before = admits();
    near.exec(&["nft", "delete", "table", "inet", "host-firewall"])?;
    let (plan, runtime, reason) = (shop.review().await?, "machine:near/runtime".parse::<Address>()?, Reason::Drifted(["upkeep.firewall.missingRules".to_owned()].into()));
    assert_eq!((before, admits(), plan.reasons()), (false, true, BTreeMap::from([(&runtime, &reason)])), "somebody removed the rules of the copy");
    shop.converge().await?;
    assert!(!admits(), "`apply` does not put the rules back");

    // --- [SECOND_SUPPLIER]

    let unencrypted = shop.review().await?;
    shop.deploy(&served("fifth", &[far], &network.clone().mesh(mesh()))).await?;
    hears("fifth").await?;
    let answers = answers().await?;
    let turns = answers.iter().skip(restored).dedup().collect_vec();
    assert_eq!(turns, ["fourth", "fifth"], "each call was answered, first by the former copy and then by the next one");
    assert!(!front.reaches(socket), "something answers at the former address");
    assert_eq!(front.inside(CALL, "printenv ZIRBANA_MILL_URL").await?, address, "a move changes no address of the app");

    let encrypted = shop.review().await?;
    assert_eq!([&unencrypted, &encrypted].map(|plan| ways(&plan.paths)), [way(front, at_near.address, Encryption::None), way(front, mesh_address(far)?, Encryption::Mesh)]);
    let open = Note::UnencryptedPath { from: "machine:front".parse()?, to: "machine:near".parse()?, servers: [GRIND.parse()?].into(), remedy: Remedy::Declaration };
    let is_open = |note: &&Note| matches!(note, Note::UnencryptedPath { .. });
    assert_eq!([&unencrypted, &encrypted].map(|plan| plan.notes.iter().filter(is_open).collect_vec()), [vec![&open], Vec::new()], "a mesh would close the open way");
    Ok(())
}

#[tokio::test]
async fn a_renamed_worker_leaves_no_port_open_and_its_namesake_has_rules_of_its_own() -> Outcome {
    const NEXT: NonZero<u16> = NonZero::new(8081).unwrap();
    const RULED: &str = r"nft list tables | grep -q host-firewall || exit 0
        nft list table inet host-firewall | sed -n 's/.* tcp dport \([0-9]*\) .*/\1/p'";
    let shop = Deployment::over(Network::public()?, "renamed", ["front", "near"]).await?;
    let ([front, near], north) = (&shop.machines, Network::create()?);
    let [_front, at_near] = [north.join(&front.system.container)?, north.join(&near.system.container)?];
    let calling = |names: &[(&str, NonZero<u16>, Option<&str>)]| {
        let grinding = |port: &NonZero<u16>| {
            let page = ["httpd", "-f", "-p", &port.to_string(), "-h", "/etc"].map(str::to_owned);
            Process::new().entry(page).port(port.get()).keep(kill_on_stop().ready(Ready::tcp(port.get())))
        };
        let workers = names.iter().map(|(name, port, former)| (*name, app(*name, image(BUSYBOX)).processes("web", grinding(port)).aliases(*former))).collect_vec();
        let caller = workers.iter().fold(app("web", image(BUSYBOX)).processes("call", idle()), |caller, (name, worker)| caller.resources(*name, worker));
        let placed = workers.iter().map(|(_, worker)| place(worker).on(near)).chain([place(&caller).on(front)]);
        let production = shop.production().networks(private_network("north", &north, [front, near])).place(placed);
        shop.backend().apps(workers.iter().map(|(_, worker)| worker).chain([&caller])).environments(production)
    };
    let ruled = || -> Outcome<BTreeSet<u16>> { Ok(near.exec(&["sh", "-ec", RULED])?.lines().map(str::parse).collect::<Result<_, _>>()?) };
    for (workers, situation) in [
        ([("mill", HTTP, None)].as_slice(), "before the rename"),
        (&[("press", HTTP, Some("app:mill"))], "after the rename"),
        (&[("press", HTTP, None), ("mill", NEXT, None)], "beside a new worker under the former name"),
        (&[("mill", NEXT, None)], "once the renamed worker has left"),
        (&[], "once nobody calls this machine any more"),
        (&[("mill", NEXT, None)], "before everything is removed"),
    ] {
        shop.deploy(&calling(workers)).await?;
        let running = join_all(workers.iter().map(async |(name, port, _)| published(near, &format!("app:{name}/process:web"), *port, at_near.address).await.map(|address| address.port()))).await;
        assert_eq!(ruled()?, running.into_iter().collect::<Outcome<BTreeSet<_>>>()?, "{situation}");
    }
    shop.engine(&["destroy", "production", "--workloads", "--apply"]).text().await?;
    assert_eq!(ruled()?, BTreeSet::new(), "after everything was removed from a machine that stays declared");
    Ok(())
}
