# [FIREWALL]

`zirbana-firewall` keeps nftables rules on a Linux host, here or over SSH. They load in one transaction, come back at each boot, and you can ask at any time what differs from them.

## [01]-[KEEP_A_FIREWALL]

```toml
[dependencies]
zirbana-firewall = { git = "https://github.com/bsamiee/zirbana", rev = "<revision>" }
```

State who reaches the host, and keep the UUID of your program or project as the owner of that policy.

```rust
use core::num::NonZero;
use core::time::Duration;

use uuid::Uuid;
use zirbana_firewall::{Change, Firewall, FirewallError, HostPolicy, IngressRule, Policy, Protocol};
use zirbana_machine::Machine;

async fn protect(machine: &Machine, owner: Uuid, office: ipnet::IpNet) -> Result<bool, FirewallError> {
    const SSH: NonZero<u16> = NonZero::new(22).unwrap();
    const HTTPS: NonZero<u16> = NonZero::new(443).unwrap();
    let operators = [IngressRule { protocol: Protocol::Tcp(SSH.into()), source: office }].into();
    let host = HostPolicy { ssh: [SSH].into(), public: [HTTPS].into(), admissions: operators, ..HostPolicy::default() };
    Firewall { machine, owner }.reconcile(Change::Set, &Policy { host: Some(host), ..Policy::NONE }, Duration::from_mins(2)).await?;
    Ok(Firewall::observe(machine).await?.is_some_and(|installed| installed.ruleset.is_current()))
}
```

`reconcile` installs nftables when it is missing. It works as `root`, or through `sudo` without a password, and needs systemd and `unshare` of util-linux on the host.

- `Change::Set` replaces the policy of the owner, and `Change::Open` admits what the present or the new policy admits
- Open the next policy before a rollout and set it afterwards
- `Policy::NONE` with `Change::Set` withdraws the owner. With the last one, the table, its file and its unit leave the host
- `reconcile` returns the policy the owner has now. `change.apply(&present, &policy)` calculates it without a host, so an equal one needs no change
- All owners share the table `inet host-firewall`, and what one admits is open
- With tables of their own, owners would close each other's ports, as a `drop` is final
- `/etc/nftables.d/host-firewall.nft` says in its first line whose rules they are. Restore it when it is lost, as both operations refuse without it
- `FirewallError::Excluded` changes nothing. It means that the host would refuse your next SSH connection from your present address
- Withdrawing an owner goes through, as the policies that stay belong to others
- `installed.owners.with(owner, change, &policy).admits(address, port)` answers the same question without a change, for any address

## [02]-[POLICIES]

| [INDEX] | [PART]              | [ADMITS]                                                                           |
| :-----: | :------------------ | :--------------------------------------------------------------------------------- |
|  [01]   | `Policy::published` | Listed sources at one address and TCP port of the host. Without any, nobody        |
|  [02]   | `HostPolicy`        | What follows, and no other connection to this host or a port it publishes          |
|  [03]   | `ssh`               | Open connections at these ports, and no new one                                    |
|  [04]   | `public`            | Everybody, at a TCP port of the host or one it publishes                           |
|  [05]   | `admissions`        | One source over a protocol and ports of the host, such as SSH for operators        |
|  [06]   | `forwarded`         | Connections of a source to translated addresses, such as those of pods to services |

- Without a `HostPolicy` in any policy, the rules concern the published ports alone, and every other port stays as it was
- `Policy::publishing` takes the sockets that listen and the openings of a [`Path`](../../networking/reachability/README.md)
- `published` has the port callers dial, whoever answers: a container behind Docker's address translation, Docker's proxy or a process of the host
- Programs on the host itself always reach a published port
- `0.0.0.0` and `::` stand for every address of their family
- Ports that Docker picks have to be known before the rule
- Traffic of a `Source` with an `interface` has to arrive there. Docker answers on a mesh address for neighbors on every other interface too
- Ports in more than one policy admit the sources of each
- `Protocol::Icmp` changes nothing, as every policy lets ICMP in. `Protocol::Any` admits a source to every port of the host
- Open connections stay when a policy closes their port
- With a `HostPolicy`, every UDP port that Docker publishes is closed
- Drops in any table win, so firewalld or ufw would refuse what a `HostPolicy` admits
- `reconcile` answers `FirewallError::Managed` where one of them runs, before it changes anything
- `Manager::active` asks the same for a program that opens ports by other means
- Without a `HostPolicy`, the rules concern published ports alone, and such a manager stays as it is

Every open SSH connection stays, also through the first installation. Its packets carry `ack`, which the rules let through at the ports in `ssh`. A new connection begins with a packet without it, so this rule lets nobody in.

## [03]-[RULES_OF_YOUR_OWN]

`Ruleset` keeps any tables in the same way, in the language of nft.

```rust
let table = Table { family: Family::Inet, name: "guests".to_owned(), body: "chain forward { type filter hook forward priority 10; iifname \"guest0\" drop; }".to_owned() };
let ruleset = Ruleset { name: "guests".to_owned(), comment: "Guests reach nothing behind this host".to_owned(), tables: vec![table] };
ruleset.install(&machine, Duration::from_mins(2)).await?;
```

- Rules stand in `/etc/nftables.d/<name>.nft` below their comment, and load through `<name>.service`, before the network
- Each start, reload and stop of `nftables.service` flushes the tables of everybody
- `nftables.service.d/<name>.conf`, a drop-in, loads yours again right after it
- Tables that `tables` no longer names are deleted. `Ruleset::remove` needs the name alone
- Name the protocols nft knows itself (`tcp`, `udp`, `icmp`, `icmpv6`), or write numbers. Other names need `/etc/protocols`, which small systems lack

## [04]-[DRIFT]

`Firewall::observe` reads the policies of all owners at once. It loads their rules into a private network namespace and compares what the host's own nft lists in both places. Another version or spelling therefore makes no difference.

| [INDEX] | [FIELD]               | [SAYS]                                                                           |
| :-----: | :-------------------- | :------------------------------------------------------------------------------- |
|  [01]   | `is_saved`            | File holds these rules                                                           |
|  [02]   | `is_enabled`          | Systemd loads them at boot and after `nftables.service`, by the files as written |
|  [03]   | `difference.missing`  | Declared rules that are gone                                                     |
|  [04]   | `difference.foreign`  | Rules of somebody else in these tables. A rule in another place is in both lists |
|  [05]   | `difference.admitted` | Interfaces that a rule in these tables opens as a whole                          |

NetBird's client writes such rules into every table of a host, and puts them back within a second. They count as no difference, and it is your decision whether that interface may be open.

`FirewallError::Contested` means that another program added or removed rules while yours were loaded. Yours are saved, and the difference names the others. `FirewallError::kind` is `ResourceBusy` for it, and `InvalidInput` for a policy the host cannot take.
