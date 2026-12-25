# [COMPUTE]

`zirbana-compute` manages machines, disks, snapshots, images and reserved addresses on cloud, hosting and Incus accounts. It also reads machine offers with their prices, quotas and reservations.

Each kind of resource follows the `Supplier` contract of [`zirbana-accounts`](../accounts/README.md). A caller finds, adopts, creates, changes and removes a disk the way it does a machine.

## [01]-[PROVIDERS]

Each provider is a feature. No feature is on by default. Implement `Supplier` for a type of your own to add another provider.

| [INDEX] | [FEATURE]      | [ACCOUNT]                      | [DISKS_AND_IMAGES] | [ADDRESSES] |    [OFFERS]    | [QUOTAS] |
| :-----: | :------------- | :----------------------------- | :----------------: | :---------: | :------------: | :------: |
|  [01]   | `aws`          | `aws::Account`                 |        Yes         |     Yes     |      Yes       |   Yes    |
|  [02]   | `azure`        | `azure::Subscription`          |        Yes         |     Yes     |      Yes       |   Yes    |
|  [03]   | `digitalocean` | `digitalocean::Team`           |        Yes         |     Yes     |      Yes       |   Yes    |
|  [04]   | `google`       | `google::Project`              |        Yes         |     Yes     |      Yes       |   Yes    |
|  [05]   | `hostinger`    | `machines::hostinger::Account` |         No         |     No      |      Yes       |    No    |
|  [06]   | `incus`        | `incus::Project`               |        Yes         |     No      | Without prices |   Yes    |

## [02]-[LAUNCH_A_MACHINE]

```toml
[dependencies]
tokio = { version = "1", features = ["time"] }
uuid = "1"
zirbana-accounts = { version = "0.0.0", features = ["digitalocean"] }
zirbana-compute = { version = "0.0.0", features = ["digitalocean"] }
```

```rust
use tokio::time::{Duration, sleep};
use uuid::Uuid;
use zirbana_accounts::digitalocean::{Client, Team};
use zirbana_accounts::{Lookup, Observation, ProviderError, Supplier};
use zirbana_compute::machines::{BootDisk, Machine, Request, Size, digitalocean};

pub async fn builder(token: &str, public_key: &str, owner: Uuid) -> Result<Observation<Machine>, ProviderError> {
    let team = Team::new(Client::connect(token)?, Some("fra1".to_owned()));
    let machines: &dyn Supplier<Machine> = &team;
    let size = Size::Named("s-1vcpu-1gb".to_owned());
    let launch = digitalocean::Launch { image: "debian-13-x64".to_owned(), vpc: None, subnet: None, ipv6: false, user: "deploy".to_owned() }.into();
    let request = Request { name: "builder", size: &size, boot: BootDisk::default(), network: None, public_key, launch: &launch };
    let submission = machines.create(request, owner).await?;
    let lookup = submission.id.as_deref().map_or(Lookup::Owner(owner), Lookup::Id);
    loop {
        match machines.read(lookup).await? {
            Some(machine) if machine.ready || machine.failure.is_some() => break Ok(machine),
            _ => sleep(Duration::from_secs(5)).await,
        }
    }
}
```

A machine that will never become ready states why in `failure`. Store `owner` before the call. After a lost reply, read `Lookup::Owner(owner)`. `Supplier::replay` states whether the same request can be sent again.

## [03]-[CHANGES]

| [INDEX] | [RESOURCE] | [CREATED_FROM]                                 | [CHANGES]                                                    |
| :-----: | :--------- | :--------------------------------------------- | :----------------------------------------------------------- |
|  [01]   | `Machine`  | Size, boot disk, network and `Launch` settings | Power on, off or cut, resize, and the retention of its disks |
|  [02]   | `Disk`     | Size and kind, or a snapshot                   | Grow, attach and detach                                      |
|  [03]   | `Snapshot` | One disk                                       | None                                                         |
|  [04]   | `Image`    | Stopped machine                                | None                                                         |
|  [05]   | `Address`  | Address family, with a machine where supported | Assign, move and unassign                                    |

- `Resource::compare` answers what a change would do to an observed resource, before anything is sent
- Stop a machine before removing it, and detach a disk or address first. A removal sent while it still stops does nothing, so send it again. A machine that failed to start can be removed as it is
- `Change::Retain` decides whether each disk outlives its machine. Set it before the removal
- `Power::Off` asks the guest to stop, and `Power::Cut` stops it without the guest. Hostinger has one stop, `Power::Off`
- `Power::On` resumes a suspended machine. On Google Cloud, resume one before you stop it
- `PowerState::Halted` is an Azure machine that is off and still billed. Send `Power::Off` again to release it
- `Address::moves_directly` is true on AWS and DigitalOcean. Elsewhere, unassign the address before assigning it
- Repeat a change until `compare` answers `Settled`. Google Cloud keeps one disk with each request
- An image is captured from a stopped machine
- `Observation::failure` holds the reason a provider gives for a resource that will never become ready

## [04]-[SURVEY_AN_ACCOUNT]

`inventory::Compute` belongs to the same accounts. Its `survey` reads the machines, disks, snapshots, images and addresses of an account and location before a team adopts any of them.

```rust
use zirbana_accounts::{Declaration, Records};
use zirbana_compute::inventory::{Compute, Declared, Inventory};
use zirbana_compute::machines::{Change, Size};

pub async fn review(account: &dyn Compute, records: &Records, machine: &str, size: &Size) -> Inventory {
    let machines = vec![Declaration { id: machine, changes: vec![Change::Resize(size)] }];
    account.survey(records, &Declared { machines, ..Declared::default() }).await
}
```

`Inventory` serializes whole and prints one line per resource with its holder, its changes and its conflicts. A kind the provider does not offer is `None`. `Declared` names a disk or address with the machine it attaches to, which the survey reads first.

## [05]-[OFFERS]

`offers::Catalog` belongs to the same accounts. `offers` reads every size a location sells, or the one it is given, and `offer` returns that one. From `quotas::Allowance`, `quotas` and `reservations` state how much of a size the account can still start. A quota the provider reports in part is an error beside the complete ones. `warnings` and `price_warnings` list each fact the provider left out of an offer.

## [06]-[PROVIDER_DETAILS]

AWS:
- `Launch::public_ip` states whether an instance gets a public address. Without it, the setting of the subnet at that moment decides
- Quotas count the vCPUs of running On-Demand instances against the quota of their family, with every slot of the Capacity Reservations the account owns
- An IPv6 address counts as public by its range
- Deregistering an image keeps its snapshots until they are removed

Azure:
- Creating needs a resource group. Reading and changing work in any group. Interfaces created with a machine are deleted with it
- For an address, name the full IP configuration ID and use its address family
- Assigning a reserved address deletes the public address the machine was launched with
- `Launch::security` chooses the security type. Without it, Azure uses Trusted Launch where the image and size support it
- Snapshots are incremental. A managed image comes from a generalized x64 machine of security type `Standard`

Google Cloud:
- Prices cover machine types, bundled disks, GPUs and TPUs that the public price list sells on demand. Any other type is listed without a price
- A machine takes its SSH key from its metadata, so OS Login is off for it. An organization that enforces OS Login refuses the order
- GPU, TPU, bare metal and H4D machines, and Z3, Z4D and Z4M with much local SSD, stop for host maintenance
- Stopping a machine discards its local SSDs. Assigning an address replaces the ephemeral one of the interface

DigitalOcean:
- Name a login other than `root` in `Launch::user`. `root` starts with an expired password, which refuses every SSH command
- A reserved address records no owner. Keep the returned IP, as a lost reply leaves nothing to search for
- A quote is the size's own rate, with a cap on the sizes that have one

Hostinger:
- An order is a purchase that renews by default. `Account::quote` returns its amount, currency and term before you order
- A VPS takes the SSH key for `root`. Another login needs a post-install script that creates it
- Purchases stay `Progress::Awaiting` until paid. Removal ends the renewal, and the machine runs until its term does
- After a lost reply, `awaiting_setup` lists the machines bought since a time. `set_up` completes the one you choose

Incus:
- `Restore::Disk` brings back the disk of a snapshot and keeps the configuration. It needs Incus 6.0.6
- Volume IDs are `{pool}/{name}`. Deleting an instance deletes its root disk
- A selected region is the cluster member that a new instance or volume starts on
- An address counts as public by its range, so a machine on a private bridge has none
