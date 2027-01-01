use core::error::Error;
use core::net::Ipv4Addr;
use core::time::Duration;
use std::collections::{BTreeMap, BTreeSet};
use std::io;

use futures::future::join_all;
use nonempty_collections::nebts;
use uuid::Uuid;
use zirbana_accounts::Identity;
use zirbana_docker_tests::{Outage, SystemContainer, image};
use zirbana_machine::Machine;
use zirbana_mesh_networks::wireguard::{KeyChange, Member, Network, Settings};
use zirbana_mesh_networks::{Departure, Enrollment, Membership, Mesh};
use zirbana_reachability::networks::Host;
use zirbana_ssh_tests::launch_systems;

// --- [TYPES] ---------------------------------------------------------------------------

type Outcome<T = ()> = Result<T, Box<dyn Error>>;

struct Computer {
    machine: Machine,
    system: SystemContainer,
}

impl Computer {
    async fn launch<const COUNT: usize>(hostnames: [&str; COUNT]) -> Outcome<[Self; COUNT]> {
        let systems = launch_systems(&zirbana_docker_tests::Network::create()?, hostnames, &[]).await?;
        Ok(systems.map(|(system, client)| Self { machine: client.into(), system }))
    }

    fn hostname(&self) -> &str { &self.system.hostname }
    fn reaches(&self, address: Ipv4Addr) -> bool { self.sh(&format!("timeout 8 bash -c 'read -r banner </dev/tcp/{address}/22'")).is_ok() }
    fn sh(&self, script: &str) -> io::Result<String> { self.system.exec(&["bash", "-ec", script], "") }
}

// --- [OPERATIONS] ----------------------------------------------------------------------

async fn join(network: &Network, computers: &[&Computer]) -> Outcome<Vec<Membership>> {
    let mesh = Mesh::from(network.clone());
    let joining = computers.iter().map(async |computer| mesh.join(&computer.machine, &Enrollment { request: Uuid::new_v4(), name: computer.hostname(), within: Duration::from_mins(1) }).await);
    let memberships = join_all(joining).await.into_iter().collect::<Result<Vec<_>, _>>()?;
    connect(network).await.map(|()| memberships)
}

async fn connect(network: &Network) -> Outcome {
    let unheard = network.connect().await;
    unheard.is_empty().ok_or_else(|| format!("{unheard:?}").into())
}

async fn leave(network: Network, membership: &Membership) -> Outcome<Vec<String>> {
    let request = membership.member.owner.ok_or("a membership without its request")?;
    let Departure { unheard, .. } = Mesh::from(network).leave(request, Some(membership), None).await?;
    Ok(unheard.into_keys().collect())
}

fn address(network: &Network, name: &str) -> Outcome<Ipv4Addr> { Ok(network.addresses().iter().find(|(_, holder)| *holder == name).map(|(address, _)| *address).ok_or("a member without an address")?) }
fn keys<'joined>(memberships: impl IntoIterator<Item = &'joined Membership>) -> BTreeSet<Identity> { memberships.into_iter().map(|membership| membership.member.identity.clone()).collect() }
async fn admitted(network: &Network, computer: &Computer) -> Outcome<BTreeSet<Identity>> { Ok(network.contacts(computer.hostname()).await?.into_keys().collect()) }

// --- [FIXTURES] ------------------------------------------------------------------------

fn member(computer: &Computer, memberships: &[Membership]) -> Member {
    let address = computer.system.address.into();
    let host = Host { id: computer.hostname().to_owned(), addresses: [address].into(), public: [address].into(), egress: Some([address.into()].into()), .. };
    let recorded = memberships.iter().find(|membership| membership.name == computer.hostname());
    let identity = recorded.map(|membership| membership.member.identity.clone());
    Member { host, identity, machine: Some(computer.machine.clone()), .. }
}

fn behind_nat(member: Member) -> Member { Member { host: Host { public: BTreeSet::new(), ..member.host }, ..member } }

fn network(members: impl IntoIterator<Item = Member>) -> Outcome<Network> {
    Ok(Network::new(Settings { id: Uuid::from_u128(1), ranges: nebts!["10.77.0.0/24".parse()?], .. }, members, &BTreeMap::new())?)
}

// --- [TESTS] ---------------------------------------------------------------------------

#[tokio::test]
async fn members_and_workloads_reach_each_other_also_after_a_reboot_and_a_neighbor_reaches_none() -> Outcome {
    const POD: &str = "
        ip netns add pod
        ip link add cali0 type veth peer name eth0 netns pod
        ip link set cali0 up && ip route add 10.42.0.5/32 dev cali0 && echo 1 >/proc/sys/net/ipv4/conf/cali0/proxy_arp
        ip -n pod link set eth0 up && ip -n pod address add 10.42.0.5/32 dev eth0
        ip -n pod route add 169.254.1.1 dev eth0 && ip -n pod route add default via 169.254.1.1 dev eth0";
    let [web, data, stranger] = &Computer::launch(["web", "data", "stranger"]).await?;
    let network = network([web, data].map(|computer| member(computer, &[])))?;
    join(&network, &[web, data]).await?;
    let address = address(&network, data.hostname())?;
    stranger.sh(&format!("ip route add {address} via {}", data.system.address))?;
    let reached = || [web, data, stranger].map(|computer| computer.reaches(address));
    assert_eq!(reached(), [true, true, false], "a member, the machine itself and a neighbor");
    data.sh(POD)?;
    data.sh(&format!("ip netns exec pod timeout 8 bash -c 'read -r banner </dev/tcp/{address}/22'"))
        .map_err(|error| format!("a pod that no bridge connects does not reach its own machine: {error}"))?;
    let image = image("curl")?;
    let image = image.split('@').next().unwrap_or_default();
    data.sh(&format!("docker run --detach --name page --restart=always --publish {address}:8080:8080 --entrypoint sleep {image} infinity"))?;
    data.system.reboot()?;
    assert_eq!(data.sh("docker inspect --format '{{.State.Running}}' page")?, "true", "a container that publishes on the mesh address starts with the machine");
    assert_eq!(reached(), [true, true, false], "after the reboot");
    Ok(())
}

#[tokio::test]
async fn a_machine_that_no_longer_answers_leaves_for_good_and_a_successor_keeps_its_name_and_address() -> Outcome {
    let [web, data, lost, successor] = &Computer::launch(["web", "data", "lost", "lost"]).await?;
    let before = network([web, data, lost].map(|computer| member(computer, &[])))?;
    let memberships = join(&before, &[web, data, lost]).await?;
    let [at_web, at_data, leaver] = memberships.as_slice() else { return Err("a membership is missing".into()) };
    assert!(lost.reaches(address(&before, web.hostname())?), "the member before it is lost");
    let outage = lost.system.interrupt(Outage::Freeze)?;
    let without_data = network([member(web, &memberships), Member { machine: None, ..member(data, &memberships) }])?;
    assert_eq!(leave(without_data, leaver).await?, ["data"], "the member that nothing connects to still admits it");
    let after = || network([web, data, successor].map(|computer| member(computer, &memberships)));
    let request = leaver.member.owner.ok_or("a membership without its request")?;
    let Departure { unheard, .. } = Mesh::from(after()?).leave(request, None, None).await?;
    assert_eq!(unheard.into_keys().collect::<Vec<_>>(), Vec::<String>::new(), "by its request alone, as nobody has to know its key");
    let replaced = network([member(web, &memberships), member(data, &memberships), member(successor, &[])])?;
    let joined = join(&replaced, &[successor]).await?;
    assert_eq!(leave(replaced.clone(), leaver).await?, Vec::<String>::new(), "repeated after the successor joined");
    outage.end()?;
    assert_eq!(admitted(&replaced, web).await?, keys(joined.iter().chain([at_data])), "keys at web");
    assert_eq!(admitted(&replaced, data).await?, keys(joined.iter().chain([at_web])), "keys at data");
    assert!(!lost.reaches(address(&replaced, web.hostname())?), "the machine that left");
    assert_eq!(address(&replaced, successor.hostname())?, address(&before, lost.hostname())?);
    assert!(web.reaches(address(&replaced, successor.hostname())?), "the successor");
    Ok(())
}

#[tokio::test]
async fn an_interrupted_change_of_a_key_ends_with_one_new_key_and_a_restarted_relay_finds_its_members() -> Outcome {
    let [hub, left, right] = &Computer::launch(["hub", "left", "right"]).await?;
    let behind = |computer: &Computer| behind_nat(member(computer, &[]));
    let network = network([Member { relays: true, ..member(hub, &[]) }, behind(left), behind(right)])?;
    let memberships = join(&network, &[hub, left, right]).await?;
    let [_, former, other] = memberships.as_slice() else { return Err("a membership is missing".into()) };
    assert!(left.reaches(address(&network, right.hostname())?), "through the relay, past the rules of Docker");
    let interrupted = network.change_key(former).await?;
    assert_eq!(interrupted.unheard.len(), 0, "{:?}", interrupted.unheard);
    drop(interrupted);
    connect(&network).await?;
    let prepared = admitted(&network, hub).await?;
    assert_eq!((prepared.len(), prepared.is_superset(&keys([former, other]))), (3, true), "the hub admits the next key before the machine uses it, beside the former one");
    let KeyChange { membership, unheard, .. } = network.change_key(former).await?.complete().await?;
    assert_eq!(unheard.len(), 0, "{unheard:?}");
    let repeated = network.change_key(former).await?.complete().await?;
    assert_eq!((&repeated.membership, membership != *former), (&membership, true), "one new key, also when the change is repeated with the former membership");
    let request = membership.member.owner.ok_or("a membership without its request")?;
    assert_eq!(Mesh::from(network.clone()).observe(&left.machine, request).await?, membership, "the machine states the membership with the new key");
    assert_eq!(admitted(&network, hub).await?, keys([&membership, other]), "keys at the hub");
    let reached = || Ok::<_, Box<dyn Error>>([hub.reaches(address(&network, left.hostname())?), right.reaches(address(&network, left.hostname())?)]);
    assert_eq!(reached()?, [true, true], "the machine is reached by its new key, directly and through the relay");
    hub.system.reboot()?;
    assert_eq!(reached()?, [true, true], "after a restart of the relay, which has to find members that dial it alone");
    Ok(())
}

#[tokio::test]
async fn two_closed_ports_that_dial_each_other_meet_and_one_that_cannot_dial_its_caller_is_named() -> Outcome {
    const CLOSE: &str = "
        nft add table inet closed
        nft 'add chain inet closed input { type filter hook input priority 0; policy accept; }'
        nft add rule inet closed input ct state established,related accept
        nft add rule inet closed input udp dport 51820 drop";
    const WITHIN: Duration = Duration::from_secs(20);
    let [web, data, home] = &Computer::launch(["web", "data", "home"]).await?;
    [web, data].into_iter().try_for_each(|computer| computer.sh(CLOSE).map(drop))?;
    let sites = |memberships: &[Membership]| network([member(web, memberships), member(data, memberships), behind_nat(member(home, memberships))]);
    let joined = join(&sites(&[])?, &[web, data, home]).await?;
    let network = sites(&joined)?;
    let from_home = BTreeSet::from([home.hostname()]);
    assert_eq!(network.evidence(WITHIN).await.unreached, [(data.hostname(), from_home.clone()), (web.hostname(), from_home.clone())].into(), "`home` has no address that the others could dial");
    web.sh("nft delete table inet closed")?;
    assert_eq!(network.evidence(WITHIN).await.unreached, [(data.hostname(), from_home)].into(), "after one port was opened");
    data.sh("nft delete table inet closed")?;
    assert_eq!(network.evidence(WITHIN).await.unreached, BTreeMap::new(), "after both were opened");
    Ok(())
}
