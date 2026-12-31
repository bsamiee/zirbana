use core::assert_matches;
use core::error::Error;
use core::net::SocketAddr;
use core::num::NonZero;
use core::time::Duration;
use std::collections::BTreeSet;
use std::path::Path;

use rstest::rstest;
use uuid::Uuid;
use zirbana_docker_tests::SystemContainer;
use zirbana_firewall::{Admission, Change, Difference, Family, Firewall, FirewallError, Forwarding, HostPolicy, Manager, Policy, Protocol, Ruleset, Source, Table};
use zirbana_machine::commands::shell;
use zirbana_machine::files::Content;
use zirbana_machine::{Machine, MachineError};
use zirbana_ssh::{Client, ClientConfig};
use zirbana_ssh_tests::{Container, launch_systems};

// --- [FIXTURES] ------------------------------------------------------------------------

const WITHIN: Duration = Duration::from_mins(2);

const SAVED: &str = "/etc/nftables.d/host-firewall.nft";

const fn port<const NUMBER: u16>() -> NonZero<u16> { const { NonZero::new(NUMBER).unwrap() } }

async fn policy(machine: &Machine, public: NonZero<u16>) -> Result<Policy, Box<dyn Error>> {
    let (source, target) = machine.ssh_connection().await?.ok_or("the host has no SSH connection")?;
    let source = source.ip().into();
    let callers = BTreeSet::from([Source { range: source, interface: Some("eth0".to_owned()) }]);
    let published = [15432, 16379].map(|port| (SocketAddr::new(target.ip(), port), callers.clone()));
    let (ssh, ports) = (NonZero::try_from(target.port())?, Admission { source, protocol: Protocol::Udp, first_port: 51820, last_port: 51830 });
    let host = HostPolicy {
        ssh: [ssh].into(),
        public: [public].into(),
        admissions: [Admission::new(source, Protocol::Tcp, ssh), Admission::new(source, Protocol::Tcp, port::<8081>()), ports].into(),
        forwarded: [Forwarding { source, destination: "10.96.0.0/16".parse()? }].into(),
    };
    Ok(Policy { published: published.into(), host: Some(host) })
}

async fn installed(Firewall { machine, owner }: Firewall<'_>) -> Result<Option<(Policy, bool)>, FirewallError> {
    let installed = Firewall::observe(machine).await?;
    Ok(installed.and_then(|installed| Some((installed.owners.policy(owner)?.clone(), installed.ruleset.is_current()))))
}

struct Network {
    _system: SystemContainer,
    machine: Machine,
}

impl Network {
    async fn start() -> Result<Self, Box<dyn Error>> {
        const WITHOUT_DOCKER: &str = "--volume=/dev/null:/etc/systemd/system/docker.service:ro";
        const LINKS: &str = r#"
            for scope in all default; do echo 0 >/proc/sys/net/ipv6/conf/$scope/disable_ipv6 || exit; done
            attach() {
                ip netns add "$1" && ip link add "$1" type veth peer name eth0 netns "$1" && ip link set "$1" up && ip -n "$1" link set eth0 up || exit
                for network in "10.$2.0." "fd0$2::"; do
                    ip address add "${network}1/24" dev "$1" && ip -n "$1" address add "${network}2/24" dev eth0 && ip -n "$1" route add default via "${network}1" || exit
                done
            }
            attach first 1 && attach second 2 && attach stranger 3 && attach server 4
            echo 1 >/proc/sys/net/ipv4/ip_forward
            ip netns exec server socat TCP-LISTEN:5432,fork SYSTEM:true >/dev/null 2>&1 &
            socat TCP6-LISTEN:16379,fork SYSTEM:true >/dev/null 2>&1 &
            nft 'table ip published { chain prerouting { type nat hook prerouting priority dstnat; }; }'
            for port in '10.1.0.1 tcp dport 15432' '10.1.0.1 tcp dport 18080' '10.96.0.1 tcp dport 443'; do
                nft add rule ip published prerouting ip daddr $port dnat to 10.4.0.2:5432 || exit
            done
            while { ip -6 address show tentative; ip -all netns exec ip -6 address show tentative; } | grep -q inet6; do sleep 0.1; done"#;
        let [(system, client)] = launch_systems(&zirbana_docker_tests::Network::create()?, ["router"], &[WITHOUT_DOCKER.to_owned()]).await?;
        let machine = Machine::from(client);
        machine.exec(shell(LINKS)).await?;
        Ok(Self { _system: system, machine })
    }

    async fn connected(&self, targets: &[&str]) -> Result<BTreeSet<String>, Box<dyn Error>> {
        const DIAL: &str = r#"
            for caller in first second stranger; do
                for target do
                    timeout 2 ip netns exec "$caller" bash -c ": </dev/tcp/$target" 2>/dev/null && printf '%s %s\n' "$caller" "$target" &
                done
            done
            wait"#;
        let connected = self.machine.root().exec(shell(DIAL).args(targets)).await?;
        Ok(str::from_utf8(&connected)?.lines().map(str::to_owned).collect())
    }
}

async fn load(machine: &Machine, rules: &str) -> Result<(), MachineError> { machine.root().open(["nft", "--file", "-"]).await?.success(rules.as_bytes()).await.map(drop) }

async fn program(machine: &Machine, path: &str, script: &str) -> Result<(), MachineError> { machine.root().place([(Path::new(path), Content::file(script, 0o755))]).await.map(drop) }

// --- [TESTS] ---------------------------------------------------------------------------

// --- [HOSTS]

#[rstest]
#[tokio::test]
async fn rules_return_at_boot_and_no_caller_shuts_itself_out(#[values("ubuntu_22_04", "debian_12", "almalinux_9", "fedora")] system: &str) -> Result<(), Box<dyn Error>> {
    const LEFT: &str = "nft list ruleset && find /etc/nftables.d /etc/systemd/system -name '*host-firewall*'";
    let (mut container, client) = Container::on(system).await?;
    let machine = Machine::from(client);
    let [first, second] = [1, 2].map(|owner| Firewall { machine: &machine, owner: Uuid::from_u128(owner) });
    let admitting = policy(&machine, port::<443>()).await?;
    let admissions = BTreeSet::from([Admission::new("192.0.2.0/24".parse()?, Protocol::Tcp, port::<22>())]);
    let elsewhere = Policy { host: admitting.host.clone().map(|host| HostPolicy { admissions, ..host }), ..admitting.clone() };
    let options = ClientConfig { timeout: Duration::from_secs(2), ..container.options.clone() };
    let refused = first.reconcile(Change::Set, &elsewhere, WITHIN).await;
    first.reconcile(Change::Set, &admitting, WITHIN).await?;
    second.reconcile(Change::Set, &elsewhere, WITHIN).await?;
    let admitted = Client::open(options.clone()).await;
    first.reconcile(Change::Set, &Policy::NONE, WITHIN).await?;
    let (open, excluded) = (machine.exec(["true"]).await, Client::open(options).await);
    assert_matches!((refused, admitted), (Err(FirewallError::Excluded { .. }), Ok(_)), "its own rules alone, and beside an owner who admits it");
    assert_matches!((open, excluded), (Ok(_), Err(_)), "the open session and a new one, once that owner has left");
    first.reconcile(Change::Set, &admitting, WITHIN).await?;
    let machine = Machine::from(container.reboot().await?);
    let [first, second] = [first, second].map(|firewall| Firewall { machine: &machine, ..firewall });
    assert_eq!(installed(first).await?, Some((admitting, true)), "after a boot");
    first.reconcile(Change::Set, &Policy::NONE, WITHIN).await?;
    second.reconcile(Change::Set, &Policy::NONE, WITHIN).await?;
    assert_eq!(String::from_utf8(machine.root().exec(shell(LEFT)).await?)?, "");
    Ok(())
}

// --- [CALLERS]

#[tokio::test]
async fn a_published_port_admits_the_callers_of_all_its_policies_and_no_other_port_changes() -> Result<(), Box<dyn Error>> {
    let network = Network::start().await?;
    let published = |address: &str, source: &str| {
        let sources = [Source { range: source.parse()?, interface: None }].into();
        Ok::<_, Box<dyn Error>>(Policy { published: [(address.parse()?, sources)].into(), ..Policy::NONE })
    };
    let translated = ["10.1.0.0/24", "10.2.0.0/24"].map(|source| published("10.1.0.1:15432", source));
    let proxied = published("[::]:16379", "fd01::/64");
    for (owner, policy) in (1..).map(Uuid::from_u128).zip(translated.into_iter().chain([proxied])) {
        Firewall { machine: &network.machine, owner }.reconcile(Change::Set, &policy?, WITHIN).await?;
    }
    let connected = network.connected(&["10.1.0.1/15432", "10.1.0.1/18080", "10.1.0.1/16379", "fd01::1/16379"]).await?;
    let want = [
        ("first", "10.1.0.1/15432"),
        ("first", "10.1.0.1/18080"),
        ("first", "10.1.0.1/16379"),
        ("first", "fd01::1/16379"),
        ("second", "10.1.0.1/15432"),
        ("second", "10.1.0.1/18080"),
        ("second", "10.1.0.1/16379"),
        ("stranger", "10.1.0.1/18080"),
        ("stranger", "10.1.0.1/16379"),
    ];
    assert_eq!(connected, want.map(|(caller, target)| format!("{caller} {target}")).into(), "both ports lead to one port of the server, and a process of the host answers the third");
    Ok(())
}

#[tokio::test]
async fn a_host_policy_opens_public_ports_to_all_and_translated_services_to_their_pods() -> Result<(), Box<dyn Error>> {
    let network = Network::start().await?;
    let (operator, target) = network.machine.ssh_connection().await?.ok_or("the host has no SSH connection")?;
    let forwarded = [Forwarding { source: "10.2.0.0/24".parse()?, destination: "10.96.0.0/16".parse()? }].into();
    let ssh = NonZero::try_from(target.port())?;
    let host = HostPolicy { ssh: [ssh].into(), public: [port::<18080>()].into(), admissions: [Admission::new(operator.ip().into(), Protocol::Tcp, ssh)].into(), forwarded };
    let policy = Policy { host: Some(host), ..Policy::NONE };
    Firewall { machine: &network.machine, owner: Uuid::from_u128(1) }.reconcile(Change::Set, &policy, WITHIN).await?;
    let connected = network.connected(&["10.1.0.1/15432", "10.1.0.1/18080", "10.1.0.1/16379", "10.96.0.1/443"]).await?;
    let want = ["first 10.1.0.1/18080", "second 10.1.0.1/18080", "second 10.96.0.1/443", "stranger 10.1.0.1/18080"];
    assert_eq!(connected, want.map(str::to_owned).into());
    Ok(())
}

// --- [DRIFT]

#[tokio::test]
async fn a_host_that_another_firewall_manages_is_refused_before_a_rule_changes() -> Result<(), Box<dyn Error>> {
    const FIREWALLD: &[&str] = &["systemd-run", "--quiet", "--unit=firewalld", "sleep", "infinity"];
    const UFW: &[&str] = &["sh", "-c", "mkdir -p /etc/ufw && echo ENABLED=yes >/etc/ufw/ufw.conf && install -m 755 /dev/null /usr/sbin/ufw"];
    let (_container, client) = Container::start().await?;
    let machine = Machine::from(client);
    let (firewall, admitting) = (Firewall { machine: &machine, owner: Uuid::from_u128(1) }, policy(&machine, port::<443>()).await?);
    let published = Policy { host: None, ..admitting.clone() };
    for (manager, begin, end) in [(Manager::Firewalld, FIREWALLD, &["systemctl", "stop", "firewalld"][..]), (Manager::Ufw, UFW, &["rm", "/usr/sbin/ufw"])] {
        machine.root().exec(begin).await?;
        firewall.reconcile(Change::Set, &published, WITHIN).await?;
        let refused = firewall.reconcile(Change::Set, &admitting, WITHIN).await;
        assert_matches!(refused, Err(FirewallError::Managed { manager: found, .. }) if found == manager);
        assert_eq!(installed(firewall).await?, Some((published.clone(), true)), "rules of published ports stand beside {manager}, and nothing else changed");
        firewall.reconcile(Change::Set, &Policy::NONE, WITHIN).await?;
        machine.root().exec(end).await?;
    }
    firewall.reconcile(Change::Set, &admitting, WITHIN).await?;
    Ok(())
}

#[tokio::test]
async fn drift_names_the_rules_of_others_and_no_job_of_nftables_leaves_the_host_open() -> Result<(), Box<dyn Error>> {
    const FOREIGN: &str = r#"
        insert rule inet host-firewall input tcp dport 443 drop
        insert rule inet host-firewall input iifname "wt0" counter accept
        insert rule inet host-firewall forward oifname "wt0" ct state established,related counter accept"#;
    let (_container, client) = Container::start().await?;
    let machine = Machine::from(client);
    let firewall = Firewall { machine: &machine, owner: Uuid::from_u128(1) };
    let observed = async || Ok::<_, FirewallError>(Firewall::observe(&machine).await?.map(|installed| installed.ruleset));
    firewall.reconcile(Change::Set, &policy(&machine, port::<443>()).await?, WITHIN).await?;
    load(&machine, FOREIGN).await?;
    let changed = observed().await?.ok_or("the firewall has lost its owner")?;
    let foreign = vec!["table inet host-firewall: chain input: tcp dport 443 drop".to_owned()];
    assert_eq!((changed.is_saved, changed.is_enabled), (true, true));
    assert_eq!(changed.difference, Difference { missing: Vec::new(), foreign, admitted: ["wt0".to_owned()].into() });
    for job in ["start", "reload", "restart", "stop", "start"] {
        machine.root().exec(["systemctl", job, "nftables.service"]).await?;
        let flushed = observed().await?.ok_or("the firewall has lost its owner")?;
        assert!(flushed.is_current(), "each {job} of nftables flushes every table: {flushed:?}");
    }
    let unit = Path::new("/etc/systemd/system/host-firewall.service.d/replace.conf");
    machine.root().place([(unit, Content::file("[Service]\nExecStart=\nExecStart=/usr/bin/true\n", 0o644))]).await?;
    machine.root().exec(["systemctl", "daemon-reload"]).await?;
    let overridden = observed().await?.ok_or("the firewall has lost its owner")?;
    assert_eq!((overridden.is_enabled, overridden.difference), (false, Difference::default()), "an override of the unit changes the next boot alone");
    Ok(())
}

#[tokio::test]
async fn rules_another_program_adds_while_they_are_loaded_are_not_taken_over() -> Result<(), Box<dyn Error>> {
    const CONTENDER: &str = r#"#!/bin/sh
        /usr/sbin/nft "$@" || exit
        test "$2" = /etc/nftables.d/host-firewall.nft || exit 0
        exec /usr/sbin/nft insert rule inet host-firewall input tcp dport 443 drop"#;
    let (_container, client) = Container::start().await?;
    let machine = Machine::from(client);
    let (firewall, request) = (Firewall { machine: &machine, owner: Uuid::from_u128(1) }, policy(&machine, port::<443>()).await?);
    program(&machine, "/usr/local/bin/nft", CONTENDER).await?;
    machine.root().ensure_packages(&["nftables"], WITHIN).await?;
    let changed = firewall.reconcile(Change::Set, &request, WITHIN).await;
    assert_matches!(changed, Err(FirewallError::Contested { difference, .. }) if difference.missing.is_empty() && difference.foreign.len() == 1);
    Ok(())
}

// --- [OWNERS]

#[tokio::test]
async fn owners_share_one_table_and_neither_a_failed_removal_nor_a_lost_file_takes_the_rules_of_a_neighbor() -> Result<(), Box<dyn Error>> {
    const KEEPS_TABLES: &str = r#"#!/bin/sh
        test "$*" = "--file -" && test /proc/self/ns/net -ef /proc/1/ns/net && exit 1
        exec /usr/sbin/nft "$@""#;
    let (_container, client) = Container::start().await?;
    let machine = Machine::from(client);
    let [first, second] = [1, 2].map(|owner| Firewall { machine: &machine, owner: Uuid::from_u128(owner) });
    let (old, new, neighbor) = (policy(&machine, port::<80>()).await?, policy(&machine, port::<443>()).await?, policy(&machine, port::<8443>()).await?);
    first.reconcile(Change::Set, &old, WITHIN).await?;
    second.reconcile(Change::Set, &neighbor, WITHIN).await?;
    let opened = first.reconcile(Change::Open, &new, WITHIN).await?;
    let public = [port::<80>(), port::<443>()].into();
    assert_eq!(opened, Policy { host: new.host.clone().map(|host| HostPolicy { public, ..host }), ..new.clone() }, "both releases of a rollout are reached");
    assert_eq!(first.reconcile(Change::Set, &new, WITHIN).await?, new);
    assert_eq!((installed(first).await?, installed(second).await?), (Some((new, true)), Some((neighbor.clone(), true))));
    first.reconcile(Change::Set, &Policy::NONE, WITHIN).await?;
    assert_eq!((installed(first).await?, installed(second).await?), (None, Some((neighbor.clone(), true))));
    program(&machine, "/usr/local/sbin/nft", KEEPS_TABLES).await?;
    assert_matches!(second.reconcile(Change::Set, &Policy::NONE, WITHIN).await, Err(FirewallError::Machine(MachineError::Command { .. })));
    machine.root().place([(Path::new("/usr/local/sbin/nft"), Content::Absent)]).await?;
    assert_eq!(installed(second).await?, Some((neighbor.clone(), true)), "a removal that failed leaves its owner to repeat it");
    let saved = machine.root().read(Path::new(SAVED)).await?.ok_or("the host has no saved rules")?;
    machine.root().place([(Path::new(SAVED), Content::Absent)]).await?;
    assert_matches!(first.reconcile(Change::Set, &neighbor, WITHIN).await, Err(FirewallError::Unattributed { .. }), "the rules of the second owner are still there");
    machine.root().place([(Path::new(SAVED), Content::file(saved, 0o644))]).await?;
    second.reconcile(Change::Set, &Policy::NONE, WITHIN).await?;
    assert_eq!((installed(second).await?, machine.root().read(Path::new(SAVED)).await?), (None, None));
    Ok(())
}

// --- [RULESETS]

#[tokio::test]
async fn a_ruleset_drops_the_tables_it_no_longer_names_and_leaves_by_its_name_alone() -> Result<(), Box<dyn Error>> {
    let (_container, client) = Container::start().await?;
    let machine = Machine::from(client);
    let ruleset = |tables: &[(Family, &str)]| Ruleset {
        name: "trial".to_owned(),
        comment: "Trial\nof two lines".to_owned(),
        tables: tables.iter().map(|&(family, table)| Table { family, name: table.to_owned(), body: "chain forward { type filter hook forward priority 10; }".to_owned() }).collect(),
    };
    let listed = async || Ok::<_, Box<dyn Error>>(String::from_utf8(machine.root().exec(shell("nft list tables")).await?)?.lines().map(str::to_owned).collect::<BTreeSet<_>>());
    let (former, next) = (ruleset(&[(Family::Ip, "former")]), ruleset(&[(Family::Inet, "next"), (Family::Bridge, "next"), (Family::Inet, "beside")]));
    former.install(&machine, WITHIN).await?;
    next.install(&machine, WITHIN).await?;
    assert_eq!((listed().await?, next.observe(&machine).await?.is_current()), (["table bridge next", "table inet beside", "table inet next"].map(str::to_owned).into(), true));
    assert!(!former.observe(&machine).await?.is_current(), "its table is gone");
    Ruleset::remove(&machine, "trial").await?;
    assert_eq!((listed().await?, next.observe(&machine).await?.is_enabled), (BTreeSet::new(), false));
    Ok(())
}
