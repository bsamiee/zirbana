use core::error::Error;
use core::net::Ipv4Addr;
use core::time::Duration;
use std::collections::{BTreeMap, BTreeSet};

use futures::future::join_all;
use ipnet::Ipv4Net;
use nonempty_collections::nebts;
use uuid::Uuid;
use zirbana_docker_tests::{Outage, image};
use zirbana_mesh_networks::wireguard::{KeyChange, Member, Network, PublicKey, Settings};
use zirbana_mesh_networks::{Departure, Enrollment, Membership, Mesh};
use zirbana_reachability::networks::Host;

use super::machines::Computer;

// --- [TYPES] ---------------------------------------------------------------------------

type Outcome<T = ()> = Result<T, Box<dyn Error>>;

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

fn address(network: &Network, name: &str) -> Outcome<Ipv4Addr> { Ok(network.addresses().get(name).ok_or("a member without an address")?.iter().next().copied().ok_or("no address")?) }
fn keys<'joined>(memberships: impl IntoIterator<Item = &'joined Membership>) -> Outcome<BTreeSet<PublicKey>> { Ok(memberships.into_iter().map(PublicKey::try_from).collect::<Result<_, _>>()?) }
async fn admitted(network: &Network, computer: &Computer) -> Outcome<BTreeSet<PublicKey>> { Ok(network.contacts(computer.hostname()).await?.into_keys().collect()) }

// --- [FIXTURES] ------------------------------------------------------------------------

fn member(computer: &Computer, memberships: &[Membership]) -> Outcome<Member> {
    let address = computer.system.address.into();
    let host = Host { id: computer.hostname().to_owned(), addresses: [address].into(), egress: Some([address.into()].into()), .. };
    let recorded = memberships.iter().find(|membership| membership.name == computer.hostname());
    let key = recorded.map(PublicKey::try_from).transpose()?;
    Ok(Member { host, public: [address].into(), key, machine: Some(computer.machine.clone()), .. })
}

fn network(members: impl IntoIterator<Item = Outcome<Member>>) -> Outcome<Network> {
    let members = members.into_iter().collect::<Result<Vec<_>, _>>()?;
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
    let without_data = network([member(web, &memberships), member(data, &memberships).map(|member| Member { machine: None, ..member })])?;
    assert_eq!(leave(without_data, leaver).await?, ["data"], "the member that nothing connects to still admits it");
    let after = || network([web, data, successor].map(|computer| member(computer, &memberships)));
    let request = leaver.member.owner.ok_or("a membership without its request")?;
    let Departure { unheard, .. } = Mesh::from(after()?).leave(request, None, None).await?;
    assert_eq!(unheard.into_keys().collect::<Vec<_>>(), Vec::<String>::new(), "by its request alone, as nobody has to know its key");
    let replaced = network([member(web, &memberships), member(data, &memberships), member(successor, &[])])?;
    let joined = join(&replaced, &[successor]).await?;
    assert_eq!(leave(replaced.clone(), leaver).await?, Vec::<String>::new(), "repeated after the successor joined");
    outage.end()?;
    assert_eq!(admitted(&replaced, web).await?, keys(joined.iter().chain([at_data]))?, "keys at web");
    assert_eq!(admitted(&replaced, data).await?, keys(joined.iter().chain([at_web]))?, "keys at data");
    assert!(!lost.reaches(address(&replaced, web.hostname())?), "the machine that left");
    assert_eq!(address(&replaced, successor.hostname())?, address(&before, lost.hostname())?);
    assert!(web.reaches(address(&replaced, successor.hostname())?), "the successor");
    Ok(())
}

#[tokio::test]
async fn a_member_that_did_not_hear_of_a_narrower_network_keeps_its_former_address_until_it_does() -> Outcome {
    let [web, data] = &Computer::launch(["web", "data"]).await?;
    let (former, next) = ("10.77.0.0/24".parse::<Ipv4Net>()?, "10.78.0.0/24".parse::<Ipv4Net>()?);
    let ranged = |ranges, memberships: &[Membership], is_silent: bool| {
        let heard = member(data, memberships)?;
        let members = [member(web, memberships)?, Member { machine: heard.machine.filter(|_| !is_silent), ..heard }];
        Ok::<_, Box<dyn Error>>(Network::new(Settings { id: Uuid::from_u128(1), ranges, .. }, members, &BTreeMap::new())?)
    };
    let both = join(&ranged(nebts![former, next], &[], false)?, &[web, data]).await?;
    let addresses = |computer: &Computer| -> Outcome<BTreeSet<String>> {
        const SHOW: &str = r#"ip -oneline -4 address show dev "$(wg show interfaces)" | awk '{ sub("[.][0-9]+/.*", "", $4); print $4 }'"#;
        Ok(computer.sh(SHOW)?.lines().map(str::to_owned).collect())
    };
    let [narrow, wide] = [BTreeSet::from(["10.78.0".to_owned()]), BTreeSet::from(["10.77.0".to_owned(), "10.78.0".to_owned()])];
    assert_eq!([addresses(web)?, addresses(data)?], [wide.clone(), wide.clone()]);
    let unheard = ranged(nebts![next], &both, true)?.connect().await;
    assert_eq!(unheard.into_keys().collect::<Vec<_>>(), ["data"]);
    assert_eq!([addresses(web)?, addresses(data)?], [narrow.clone(), wide]);
    let network = ranged(nebts![next], &both, false)?;
    connect(&network).await?;
    assert_eq!([addresses(web)?, addresses(data)?], [narrow.clone(), narrow]);
    assert!(web.reaches(address(&network, data.hostname())?), "at the address that both have now");
    Ok(())
}

#[tokio::test]
async fn a_new_key_keeps_connections_open_wherever_its_change_stops_and_a_restarted_relay_finds_its_members() -> Outcome {
    const HOLD: &str = r#"
        rm -f /run/switched /run/alive
        nohup bash -c '
            exec 3<>/dev/tcp/$1/22 && read -r banner <&3 && touch /run/open
            until [ -e /run/switched ]; do sleep 0.05; done
            printf "SSH-2.0-client\r\n" >&3 && timeout 10 head -c 1 <&3 >/run/alive
        ' bash ADDRESS >/dev/null 2>&1 &
        until [ -e /run/open ]; do sleep 0.05; done"#;
    let [hub, left, right] = &Computer::launch(["hub", "left", "right"]).await?;
    let behind = |computer: &Computer| member(computer, &[]).map(|member| Member { public: BTreeSet::new(), ..member });
    let network = network([member(hub, &[]).map(|member| Member { relays: true, ..member }), behind(left), behind(right)])?;
    let memberships = join(&network, &[hub, left, right]).await?;
    let [_, former, other] = memberships.as_slice() else { return Err("a membership is missing".into()) };
    assert!(left.reaches(address(&network, right.hostname())?), "through the relay, past the rules of Docker");
    left.sh(&HOLD.replace("ADDRESS", &address(&network, hub.hostname())?.to_string()))?;
    let interrupted = network.change_key(former).await?;
    assert_eq!(interrupted.unheard.len(), 0, "{:?}", interrupted.unheard);
    drop(interrupted);
    connect(&network).await?;
    let KeyChange { membership, unheard, .. } = network.change_key(former).await?.complete().await?;
    assert_eq!(unheard.len(), 0, "{unheard:?}");
    left.sh("touch /run/switched; for attempt in {1..100}; do [ -s /run/alive ] && exit; sleep 0.1; done; exit 1")?;
    let repeated = network.change_key(former).await?.complete().await?;
    assert_eq!((&repeated.membership, membership != *former), (&membership, true), "one new key, also when the change is repeated with the former membership");
    let request = membership.member.owner.ok_or("a membership without its request")?;
    assert_eq!(Mesh::from(network.clone()).observe(&left.machine, request).await?, membership, "the machine states the membership with the new key");
    assert_eq!(admitted(&network, hub).await?, keys([&membership, other])?, "keys at the hub");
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
    let sites = |memberships: &[Membership]| network([member(web, memberships), member(data, memberships), member(home, memberships).map(|member| Member { public: BTreeSet::new(), ..member })]);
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
