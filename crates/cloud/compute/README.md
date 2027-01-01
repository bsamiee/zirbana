# [COMPUTE]

`zirbana-compute` orders and manages servers, disks, snapshots, images and reserved addresses at AWS, Azure, Google Cloud, DigitalOcean, Hostinger and Incus. Before an order, it reads what a machine, disk, snapshot, image or address costs and how many your quota still allows.

Every kind has the operations of [`zirbana-accounts`](../accounts/README.md): find, create, adopt, change and remove. That package also says how to sign in. This one needs the nightly Rust of [`rust-toolchain.toml`](../../../rust-toolchain.toml).

## [01]-[ORDER_A_MACHINE]

```toml
[dependencies]
uuid = "1"
zirbana-accounts = { git = "https://github.com/bsamiee/zirbana", rev = "<revision>" }
zirbana-compute = { git = "https://github.com/bsamiee/zirbana", rev = "<revision>", features = ["digitalocean"] }
```

This function buys a server and waits up to five minutes until it runs.

```rust
use std::time::Duration;

use uuid::Uuid;
use zirbana_accounts::digitalocean::Team;
use zirbana_accounts::{ObjectReference, Observation, ProviderError, Supplier};
use zirbana_compute::LoginKey;
use zirbana_compute::machines::{Machine, MachineOrder, Request, Size, digitalocean};

pub async fn builder(token: &str, public_key: &str, owner: Uuid, earlier: Option<Duration>) -> Result<(ObjectReference, Observation<Machine>), ProviderError> {
    let team = Team::connect(token, Some("fra1"))?;
    let machines: &dyn Supplier<Machine> = &team;
    let launch = digitalocean::Launch { image: "debian-13-x64".to_owned(), .. };
    let order = MachineOrder { size: Size::Named("s-1vcpu-1gb".to_owned()), launch: Some(Box::new(launch)), .. };
    let request = Request { name: "builder", order: &order, login: LoginKey { user: "deploy", public: public_key }, .. };
    machines.order(&request, owner, earlier, Duration::from_mins(5)).await
}
```

Save `owner` and the time before the call, and use a new one for each server. The Droplet has the tag `owning-request:<owner>`. After a crash, call `builder` with the same `owner` and the time that passed as `earlier`, and it returns the Droplet of the first call. DigitalOcean would sell a second server for a repeated order, so `order` sends none and fails when it finds nothing. Look for the tag in the console then. [Orders](../accounts/README.md#04-orders) has the rule for each supplier.

Log in with `public_key` as `user`, who has `sudo` without a password. `port` moves SSH to another port at the first boot. Azure, DigitalOcean and Google Cloud take another `user` than `root`. Hostinger admits `root` on port 22 alone, and another login takes a `Launch::post_install_script` of yours. SSH answers some time after the machine runs, and [`wait_for_login`](../../hosts/ssh/README.md#04-connection) waits for it.

No order was ever sent to a real account by the tests, so try yours with the smallest size first.

## [02]-[PROVIDERS]

Each provider is a feature. No feature is on by default.

| [INDEX] | [FEATURE]      | [ACCOUNT]                      | [CANNOT]                                   |
| :-----: | :------------- | :----------------------------- | :----------------------------------------- |
|  [01]   | `aws`          | `aws::Account`                 |                                            |
|  [02]   | `azure`        | `azure::Subscription`          |                                            |
|  [03]   | `digitalocean` | `digitalocean::Team`           | Choose or keep the boot disk               |
|  [04]   | `google`       | `google::Project`              |                                            |
|  [05]   | `hostinger`    | `machines::hostinger::Account` | Disks, images, addresses, quotas, `Resize` |
|  [06]   | `incus`        | `incus::Project`               | Addresses and prices, keep the boot disk   |

Credentials need these rights to do everything here:

| [INDEX] | [PROVIDER]   | [RIGHTS]                                                                                                          |
| :-----: | :----------- | :---------------------------------------------------------------------------------------------------------------- |
|  [01]   | AWS          | `ec2:Describe*`, `ec2:CreateTags` and the EC2 actions of the changes you use                                      |
|  [02]   | AWS          | For offers `pricing:GetProducts`, for quotas `servicequotas:ListServiceQuotas` and `ListAWSDefaultServiceQuotas`  |
|  [03]   | Azure        | `Contributor` on the resource group, `Reader` on the subscription                                                 |
|  [04]   | Google Cloud | `roles/compute.instanceAdmin.v1`, for addresses also `roles/compute.publicIpAdmin`                                |
|  [05]   | Google Cloud | For quotas of newer machine families `roles/cloudquotas.viewer` and `roles/monitoring.viewer`                     |
|  [06]   | DigitalOcean | Token with full access, or the scopes of each kind with `tag`, `account`, `actions`, `limits`, `sizes`, `regions` |
|  [07]   | Hostinger    | Any API token. It can buy whatever its user can                                                                   |
|  [08]   | Incus        | Certificate for the project. A restricted one suffices                                                            |

On Google Cloud, the APIs of Compute Engine, Cloud Billing, Cloud Quotas and Cloud Monitoring must be enabled in the project. A project with OS Login also needs that API, and `roles/compute.osAdminLogin` for `sudo`.

## [03]-[PRICE_AND_QUOTA]

`create`, `Resize` and `Grow` cost money, and nothing compares them with a price or your quota. This function says how many machines of one order your account may still have:

```toml
[dependencies]
jiff = "1"
```

```rust
use jiff::Timestamp;
use zirbana_accounts::ProviderError;
use zirbana_compute::machines::MachineOrder;
use zirbana_compute::offers::Catalog;

pub async fn room(account: &dyn Catalog, order: &MachineOrder) -> Result<Option<u64>, ProviderError> {
    let offer = account.offer(order, Timestamp::now()).await?;
    println!("{offer}");
    let is_complete = offer.limits.gaps.is_empty();
    Ok(offer.limits.headroom().filter(|_| is_complete).map(|(machines, _)| machines))
}
```

Pass the `order` of the request you are about to send. `MachineOrder { size, .. }` asks about a size alone. Set `boot` too, or the size of the boot disk stays unknown at AWS, Azure and Google Cloud. `Offer::limits` says what the order counts against. `Catalog::offers` lists every size without limits, as they belong to one order:
- `items` has a `Quota` for each limit, with what is used and what the order requires
- `Quota::reservations` have free slots, which the order takes first
- `gaps` names limits the supplier does not publish (`Gap::Omitted`), and what could not be read this time (`Gap::Unread`)
- `headroom` is how many such orders fit, with the quota that ends first, and `None` when no known quota counts the order
- While there are gaps, another limit can end sooner. Asking again helps only with `Gap::Unread`

Hostinger publishes no limit, so its answer is a gap alone. `Offer::is_unavailable` says whether none of the locations sells the size. Suppliers can still refuse an order within its quotas when a location has no capacity left.

`cost` of its `estimate` is what the machine costs by the hour and by the month, or the reason why nobody can say. AWS, Azure and Google Cloud bill the boot disk and the public address of a server beside it. The estimate adds them up, and `limits` has the quotas of each. What an order leaves out is read where the supplier decides it:

| [INDEX] | [SUPPLIER]   | [BOOT_DISK]                                                                       | [PUBLIC_ADDRESS]                     |
| :-----: | :----------- | :-------------------------------------------------------------------------------- | :----------------------------------- |
|  [01]   | AWS          | `gp3` in the size of the image                                                    | `public_ip`, or the existing subnet  |
|  [02]   | Azure        | Kind of the captured image, or Premium SSD where the size supports it             | `Interface::New { public_ip: true }` |
|  [03]   | Google Cloud | Standard until the second generation, balanced for C3, C3D and M3, then Hyperdisk | `external_ip: true`                  |
|  [04]   | Incus        | Compared with the disk limit of the project once it has a size                    | None                                 |

[Estimates](../costs/README.md#04-prices) hold public prices on demand, without tax, discounts and what follows from use, such as traffic or requests to a disk. `items` are parts that add up, and `gaps` say what no list states or what could not be read:
- AWS prices follow the image, so Red Hat, SUSE and Ubuntu Pro include their license. Software of the AWS Marketplace has an unknown price
- Azure and Google Cloud do not say what the license of an image costs. A note on the offer says so
- Software that a publisher sells with its image leaves the price at Azure open, and so does an image that cannot be read
- Software with a purchase plan at Azure has an unknown price
- Disks cost their capacity and the IOPS and throughput beyond the free ones. `io1`, `io2`, `pd-extreme` and Ultra disks need theirs in the order
- Adaptive volumes at AWS (`gp3a`, `io2a`) are billed for the data they store, so they show a price per GiB
- Snapshots and images are billed by the bytes they store, so their price is one per GiB or GB
- Snapshots at Azure are priced and counted with a copy in every zone if the region sells that, as Azure creates them so
- Hostinger sells prepaid terms, so an order with a `Launch` shows the term it names. Incus has no prices

`Catalog::quote` answers for an `Order` of anything else: a disk, a snapshot, an image, a public address that a machine has or a reserved one that waits for a machine. `Quote` has the futures `estimate` and `limits`, and each asks the supplier only when you await it:

```rust
use zirbana_compute::offers::Order;

pub async fn snapshot(account: &dyn Catalog) -> Result<String, ProviderError> {
    let (estimate, limits) = account.quote(&Order::Snapshot, Timestamp::now()).await?.read().await;
    Ok(format!("{estimate}, {limits}"))
}
```

This function prices a server with a data disk and a reserved address. Call it with an account of each supplier to compare them:

```rust
use core::iter;

use futures::future::join_all;
use zirbana_compute::addresses::AddressFamily;
use zirbana_compute::offers::DiskOrder;
use zirbana_costs::{Partial, prices::Price};

pub async fn estimate(account: &dyn Catalog, server: &MachineOrder, disk: DiskOrder<'_>) -> Result<Partial<Price>, ProviderError> {
    let (at, others) = (Timestamp::now(), [Order::Disk(disk), Order::Address(AddressFamily::Ipv4)]);
    let server = account.offer(server, at).await?.estimate;
    let others = join_all(others.iter().map(async |order| Ok::<_, ProviderError>(account.quote(order, at).await?.estimate.await))).await;
    iter::once(Ok(server)).chain(others).collect()
}
```

`estimate.cost()?.over(Period::Month)` is the amount to hold against what the account [was charged](../costs/README.md#01-monthly_totals) for a whole month. `Charge::resource_id` names the server or disk where the supplier says which one it bills.

- `quote` returns an error for an order the supplier cannot take, such as a kind of disk its region does not sell
- Prices and limits that nobody states or that could not be read are gaps in the answers
- `DiskOrder::current` prices the new size and counts only the added capacity, twice for a regional disk at Google Cloud
- Orders have no quota where the supplier publishes none, such as snapshots at DigitalOcean. An unknown quota for a kind of disk or machine is a gap

`zirbana_costs::quotas::QuotaDemand::of` adds up orders by quota. `QuotaDemand::units` says what those you choose take from `QuotaDemand::remaining`. Each free slot of a reservation covers one of the machines in `Slots::orders`, whichever you choose. AWS reservations count for the system of the image and the zone of the account or the subnet. If no zone is known while slots are free, they are a gap, as EC2 picks the zone.

Each account reads price lists once a day, and sizes and limits once. Open a new account for a new answer.

## [04]-[CHANGES]

- `Power::Off` asks the guest to stop. `Power::Cut` is the hardest stop of each supplier
- `Cut` loses what the guest has not written. Check its filesystems afterwards
- `Cut` leaves a suspended server as it is, as that executes nothing
- `Power::forced` is the `Cut` for an `Off`. `Intent::Change` takes it for a guest that does not shut down
- EC2 and Google Cloud stop no suspended server, so `Off` resumes it first
- Incus reports an instance that was stopped with its memory as stopped. Here it is `Suspended`, as `incus start` goes on where it was
- `On` and `Off` start such an instance without that memory
- `change` sends requests until the machine is as you ask. `Off` at Azure takes more than one
- `Resize` needs a stopped machine. Hostinger sells a larger plan as an order of its own, so it is refused there
- `Size::fits` tells before the stop whether a machine has a size, could change to it, or is refused
- `Grow` enlarges a disk. Extend partition and filesystem in the guest afterwards
- DigitalOcean makes a copy as large as its snapshot, as Incus does in another pool. `order` grows it, and after `create` you send `Grow`
- `attachments::Change` puts a disk or a reserved address on a machine and takes it away. `disks::Change::Attachment` holds it for a disk
- `Attach` takes one that nothing holds. Name the machine that has it in `from` to move it from there
- Every supplier moves an address, and Google Cloud regional disks too
- Azure and Google Cloud take what moves from the former machine first, and then attach it
- `Detach` takes one from a machine. Unmount a disk in the guest first
- With a proof in `halted`, `Detach` takes a disk by force. A proof about another server, or about a suspended one, is refused
- `Placement::accepts` compares the disk identity and location with the target and its occupied slots. Use it before stopping a source server
- `Position::of` says where a disk or an address stands in a move from a source to a target
- Of more than one attachment, the one furthest from the target counts
- Where the supplier shows an immutable identity, a renamed server counts as the former one, and one made again under its name does not
- `Attachment::device` holds serials and Linux links of a block disk in the guest. Use a link if the guest or provider omits the serial
- Addresses replace the one the machine was launched with, except on DigitalOcean
- `Address::replaces` names the address of the launch while Azure has yet to remove it. `compare` asks for the change again until it is gone
- `Placement::interface` names the place on the machine. For a disk it is the whole name of the device, as `data/logs` is another one than `data`
- For an address it is a network interface, or on Azure one IP configuration of it. Leave it out for the primary interface
- `Snapshot` copies a disk, `Image` the boot disk of a stopped machine, or at Incus [of its snapshot](#075-incus_snapshots)
- New disks are raw devices without a filesystem
- To copy a snapshot, pass what you observed of it in `disks::Request`
- `review` refuses a snapshot that is not ready or larger than the disk, before anything is ordered

Azure machines that somebody shut down from inside are `PowerState::ShutDown` and still billed. `Power::Off` gives them back. DigitalOcean bills a stopped Droplet until you remove it.

`Machine::lifecycle` says what a stop means for a machine:

| [INDEX] | [LIFECYCLE]                       | [MACHINES]                                   | [STOP]            |
| :-----: | :-------------------------------- | :------------------------------------------- | :---------------- |
|  [01]   | `Persistent { local: None }`      | All others                                   | Loses nothing     |
|  [02]   | `Persistent { local: Temporary }` | Azure sizes with a temporary disk            | Empties that disk |
|  [03]   | `Persistent { local: Data }`      | Those with local SSDs                        | Erases them       |
|  [04]   | `Ephemeral`                       | AWS, Azure, Google Cloud and Incus, as below | Refused           |
|  [05]   | `Prepaid { renews }`              | Hostinger                                    | Loses nothing     |

`Lifecycle::loses_data_when_stopped` is true for the third and fourth.

`Ephemeral` machines are Spot and instance-store servers at AWS, servers with an ephemeral boot disk at Azure, TPUs at Google and ephemeral instances at Incus. `remove` ends such a machine as it runs. A `Prepaid` machine runs on until its term ends, and `renews` is then `Some(false)`. It is `None` while the subscription is unknown.

Each change is a call of `change`, which sends what is missing and returns once the machine is there. These functions give a machine another size, and end one that is not `Ephemeral` with its boot disk:

```rust
use uuid::Uuid;
use zirbana_accounts::{ObjectReference, ProviderError, Supplier};
use zirbana_compute::machines::{Change, DiskDisposition, DiskRetention, Machine, Power, Size};

pub async fn resize(machines: &dyn Supplier<Machine>, server: &ObjectReference, size: &Size) -> Result<(), ProviderError> {
    for change in [Change::Power(Power::Off), Change::Resize(size), Change::Power(Power::On)] {
        machines.change(server, &change, Uuid::new_v4(), machines.limits().step).await?;
    }
    Ok(())
}

pub async fn retire(machines: &dyn Supplier<Machine>, server: &ObjectReference) -> Result<(), ProviderError> {
    for change in [Change::Power(Power::Off), Change::Retain(DiskDisposition { boot: DiskRetention::Delete, .. })] {
        machines.change(server, &change, Uuid::new_v4(), machines.limits().step).await?;
    }
    machines.remove(server, Uuid::new_v4(), machines.limits().step).await.map(drop)
}
```

Before you retire a machine, ask `Compute::check_disks` whether a disk that would go with it belongs to somebody else or has another machine. Without `Retain`, the boot disk stays on AWS, Azure and Google Cloud and costs money. On DigitalOcean, Hostinger and Incus it is deleted with the machine. Disks you attached stay everywhere.

- `Machine::address` picks the address to dial, public before private unless you name one. Of either kind, the primary interface comes first
- Removing a machine of a persistent Spot request also cancels the request, which needs `ec2:CancelSpotInstanceRequests`
- Fleets and groups replace a machine you stop or remove, and it goes on costing money. End the fleet or take the machine out of its group first
- `Machine::recovery` names the Auto Scaling group at AWS or the managed instance group at Google Cloud

## [05]-[LOST_SERVERS]

Servers that no longer answer can still run and write to their disks. This function proves that one does not, and takes a disk from it for its successor:

```toml
[dependencies]
uuid = { version = "1", features = ["v4"] }
```

```rust
use core::{error::Error, time::Duration};

use uuid::Uuid;
use zirbana_accounts::{ObjectReference, Supplier};
use zirbana_compute::attachments::Change;
use zirbana_compute::disks::Disk;
use zirbana_compute::fencing::{Ending, Halted, fence};
use zirbana_compute::machines::Machine;

pub async fn take_over(machines: &dyn Supplier<Machine>, lost: &ObjectReference, disks: &dyn Supplier<Disk>, disk: &ObjectReference) -> Result<Halted, Box<dyn Error>> {
    let halted = fence(machines, lost, Ending::Cut, Uuid::new_v4(), Duration::from_mins(5)).await?;
    let change = Change::Detach { from: &halted.place, halted: Some(&halted) }.into();
    let freed = disks.change(disk, &change, Uuid::new_v4(), disks.limits().step).await?;
    if freed.observed.attached.is_empty() { Ok(halted) } else { Err("another server has the disk".into()) }
}
```

`fence` cuts the power, or deletes a server of `Lifecycle::Ephemeral` with `Ending::Deletion`, and asks the supplier until it reports the server as off, suspended or gone. It repeats a cut that got lost or was refused for the moment. After an error the server may still run, so start no successor. `is_final` of the error says what to do:
- `false`: call `fence` again, or let a person cut the power of the host
- `true`: another attempt changes nothing. Rights are missing, the server belongs to somebody else, or only its deletion ends it

`Machine::lifecycle` tells in advance which local disks the cut erases, or that only a deletion ends the server. Fence such a server with `Ending::Deletion`.

`Halted` is true for the moment in which the supplier answered, and somebody can start the server again later. So take its disks away, or keep it from starting, before you rely on it. `Halted::read` asks the supplier and answers with the proof, or with the server that can still run. `Halted::server` is that server as its supplier reported it, and `None` once it is gone. `Halted::of` judges an observation you have.

Some servers run again without a request of their owner. `Machine::recovery` says so, and then neither `Stopped` nor `Suspended` is a proof:
- `Group`: its group starts it or puts another one in its place. At Google Cloud, remove `created-by` from the metadata of one that left
- `Capacity`: EC2 interrupted a Spot server and starts it once it has room. `remove` ends the server and its order
- `FormerHost`: a copy can run on the cluster member it left

`Evidence::Gone` means that the supplier deleted the server, or that no server of the account has the recorded identity, under any name. The reference has to name its account, as another login misses the server too. Hostinger names no account, so a token of another customer reports every server as absent.

After an interruption, read the disk and ask `Position::of` where it stands. At `Source`, detach it if `Halted::frees` says that the proof holds for that server, and stop the server otherwise. A suspended server frees nothing, as its memory still holds the mounted filesystem. At `Free` or `Target`, attach it to the successor. With `Elsewhere`, somebody attached the disk to a third server.

| [INDEX] | [SUPPLIER]   | [CUT]                                             | [PROOF]                   |
| :-----: | :----------- | :------------------------------------------------ | :------------------------ |
|  [01]   | AWS          | `StopInstances` with `Force` and `SkipOsShutdown` | `stopped`                 |
|  [02]   | Azure        | `deallocate` with `forceDeallocate`               | `deallocated`             |
|  [03]   | Google Cloud | `stop` with `noGracefulShutdown`                  | `TERMINATED`, `SUSPENDED` |
|  [04]   | DigitalOcean | `power_off`                                       | `off` without a lock      |
|  [05]   | Hostinger    | `stop`                                            | `stopped`                 |
|  [06]   | Incus        | `stop` with `force`                               | `Stopped`                 |

Some questions stay open after the cut:
- AWS servers on a failed host can stay in `stopping`. After ten minutes, only the support of AWS helps
- `stopped` proves nothing at Azure, as the server keeps its host. Azure calls the state the last known one
- Google Cloud still gives the guest up to 120 seconds to shut down, 30 on Spot, unless you set `skipGuestOsShutdown` on the server
- [DigitalOcean](#073-digitalocean), [Hostinger](#072-hostinger) and [Incus](#074-incus_clusters) have their own sections

Schedules of your own can start a server again at every supplier. Suspend the repairs of a scale set at Azure before you rely on a member that is off, as Azure does not say whether they start it.

No supplier states that a write already on its way cannot reach a disk after that. Mount the disk with a journaling filesystem, or let the database check it, before the successor writes.

Regional disks at Google Cloud can leave a server that nobody can prove off. `Attach` with the lost server in `from` gives one to a server in the other zone, and Google Cloud then refuses writes of the former one. For any other disk that a server has, it is refused before a request.

### [05.1]-[HEALTH]

`Compute::health` tells a failed host from a failed guest, and what the supplier has announced:

```rust
use zirbana_accounts::{Observation, ProviderError};
use zirbana_compute::Compute;
use zirbana_compute::health::Health;
use zirbana_compute::machines::Machine;

pub async fn must_leave(account: &dyn Compute, machine: &Observation<Machine>) -> Result<bool, ProviderError> {
    let report = account.health(machine).await?;
    Ok(matches!(report.host, Health::Impaired { .. }) || report.events.is_some_and(|events| !events.is_empty()))
}
```

`Unreported` means that the supplier does not say, and `Undetermined` that it does not know at present. Neither means healthy. `events` is `None` where a supplier announces nothing, and empty while nothing is planned. An event starts between `starts` and `starts_by`.

| [INDEX] | [SUPPLIER]   | [HOST]               | [GUEST]                  | [DISKS]          | [EVENTS]                                          |
| :-----: | :----------- | :------------------- | :----------------------- | :--------------- | :------------------------------------------------ |
|  [01]   | AWS          | System status check  | Instance status check    | EBS status check | Scheduled events, and GPUs that slow down         |
|  [02]   | Azure        | Resource Health      | Crash, or VM agent state |                  | Maintenance windows, predicted hardware failures  |
|  [03]   | Google Cloud | Only during a repair |                          |                  | Maintenance, for families Google announces it for |
|  [04]   | DigitalOcean |                      |                          |                  | End of a spot Droplet                             |
|  [05]   | Hostinger    |                      |                          |                  |                                                   |
|  [06]   | Incus        | Cluster member       | Status of the instance   |                  | Evacuation of the cluster member                  |

Failed checks are no proof that a server is off. Only `fence` gives one.

## [06]-[EXISTING_MACHINES]

`survey` reads all objects of one kind and says who holds each. Use it before you adopt anything. It changes nothing.

```rust
use zirbana_accounts::{Records, Supplier, Survey};
use zirbana_compute::machines::Machine;

pub async fn review(machines: &dyn Supplier<Machine>, records: &Records, machine: &str) -> Survey<Machine> { machines.survey(records, &[machine]).await }
```

Every account is a `&dyn Supplier<Machine>`, which `machines` returns for a `dyn Compute`. `Compute::suppliers` has its disks, snapshots, images and addresses, each where the supplier offers them.

When you reclaim a marked machine, its disks with the same former mark must report a single attachment to that machine at the recorded slot. They receive the new mark too. On Azure this also covers the marked network card and address.

`Records` holds the objects and orders you know. `Survey` prints one line for each object with its holder. Objects you name are read even where a listing leaves them out, and an ID nobody knows is `absent`. While a listing could not be read in full, no ID counts as `absent`, and `failures` says why. The listing alone finds an object whose ID you wrote with other capitals.

To see what an adoption would change, compare the object you found, as in `machines.compare(&surveyed.found, &Change::Resize(&size))`. The answer has the desired and the observed value of each field. Those of `attached` say where the disk or the address stands, as a `Position`.

## [07]-[PROVIDER_DETAILS]

- Azure: images need a machine that you generalized in the guest, which never starts again, and launched with `Security::Standard`
- AWS: removed images take their snapshots along, which needs `ec2:DeleteSnapshot`. A snapshot that another image uses stays
- DigitalOcean: reserved addresses record no owner, so store the IP that `create` returns
- Incus: volumes of kind `filesystem` are attached with `disks::incus::mount`, which takes the path in the guest
- Incus: `Grow`, `adopt` and `release` send the description of a volume back as they read it
- Incus: an edit of the description in that moment is lost without an error, so make it again

At Google Cloud:
- With OS Login in a project, `create` adds the key to the profile of the signed-in account, where it stays
- `Request::login` has no effect there. `Compute::key_authority` answers with `Account` and the user of that profile, if it holds the key
- `Compute::key_authority` distinguishes guest keys from keys in instance metadata, and fails if the keys of the project are unreadable
- It follows the settings in effect on the instance, whether the instance, its zone or its project states them
- Inherited project keys and expiring keys return `KeyAuthority::Shared`. Like those of OS Login, they stay under provider control
- `Compute::change_key` authorizes or revokes one key in instance metadata, preserves other entries and refuses changes to shared keys
- Regional disks and global addresses have their resource path as ID. `create` orders zonal disks and regional addresses
- `Attachment::location` holds the zone of the machine, as names repeat between zones
- `Attachment::from` takes it from a `Placement` or an `ObjectReference`
- Reserved IPv6 addresses are /96 ranges of a subnet with external IPv6. Pass the machine one is for, or state its subnet and user in `SubnetRange`
- `Detach` of such a range leaves the interface with IPv4. An interface with IPv6 alone keeps its range as long as the machine exists

### [07.1]-[NETWORK_OF_A_NEW_MACHINE]

`launch` states the network in the words of its supplier. What a supplier does not do has no field there:

| [INDEX] | [SUPPLIER]   | [NETWORK]                          | [PUBLIC_IPV4]              | [IPV6]                  | [FORWARDS_FOR_OTHERS] |
| :-----: | :----------- | :--------------------------------- | :------------------------- | :---------------------- | :-------------------- |
|  [01]   | AWS          | `subnet`                           | `public_ip`, or the subnet | As the subnet assigns   | Set after the order   |
|  [02]   | Azure        | `interface` and `subnet`           | `Interface::New`           | On an existing one      | `ip_forwarding`       |
|  [03]   | DigitalOcean | `vpc` and `subnet`, or the default | Always                     | `ipv6`, a public one    | Always                |
|  [04]   | Google Cloud | `network` or `subnetwork`          | `external_ip`              | `ipv6`, from the subnet | `ip_forwarding`       |
|  [05]   | Hostinger    | Fixed by the plan                  | Always                     | Fixed by the plan       |                       |
|  [06]   | Incus        | `network`, or that of the profiles |                            | As the network assigns  | `ip_forwarding`       |

- AWS: with `public_ip: None`, the subnet decides about a public address
- AWS: EC2 drops what a machine forwards while its network interface checks source and destination
- AWS: `IpForwarding` of [`zirbana-virtual-networks`](../../networking/virtual-networks/README.md#03-declaration) turns that check off
- State the machine in the `routes` of a subnet there, and a run does it. The routes to a Droplet come from there too, which needs no setting
- Azure: `Interface::Existing` takes the ID of a network interface, which brings its own addresses
- Azure: `subnet` and `ip_forwarding: true` then say what that interface has to have, and `create` refuses another one
- Google Cloud: state in `ipv6` who can reach the addresses of the subnet, `Public` for an external range and `Private` for an internal one
- Incus: machines forward unless a profile filters their addresses. `ip_forwarding: true` refuses such a profile
- Everywhere, the operating system of the machine has to forward as well

### [07.2]-[HOSTINGER]

Hostinger sells a subscription that renews and charges the default payment method. `status` does more than read: once an order is paid, it sends the setup, so ask it until it is `Finished`. `Progress::Awaiting` means that the order is unpaid, or that you have to finish its setup in hPanel. Do not order again. `remove` turns off the renewal without a stop, and returns the server, which runs until its term ends. `rebuild` and `restore` overwrite the server, the second with its snapshot or a backup.

When a purchase gets no answer, its server can stand in the account without the host name that marks your order, and is billed. This function shows what nobody set up yet, or sets the server up that a person chose from it:

```rust
use uuid::Uuid;
use zirbana_accounts::{Operation, ProviderError};
use zirbana_compute::Compute;
use zirbana_compute::machines::Request;

pub async fn resume(account: &dyn Compute, request: &Request<'_>, owner: Uuid, chosen: Option<&str>) -> Result<Option<Operation>, ProviderError> {
    match chosen {
        Some(server) => account.set_up(server, request, owner).await.map(Some),
        None => {
            account.orphans(request).await?.iter().for_each(|orphan| println!("{orphan}"));
            Ok(None)
        }
    }
}
```

`orphans` lists the subscriptions that renew, have the plan of the request and no server that was set up. The last purchase comes first, and `machine` is `None` until Hostinger makes the server. Let the owner of the account choose, also when it lists one alone:
- Hostinger names no order it lost the answer to, so a purchase made by hand or by another order looks the same until it is set up
- Payments can settle hours later. An empty list does not prove that nothing was bought, so look into hPanel before you order again
- `set_up` refuses a server that another order has set up, and `hostinger::Client::set_renewal` turns off the renewal of one you do not want

Larger plans are upgrades of the subscription. `Account::subscription` lists those on offer in `upgrade_prices`, each with the ID that `price` takes here:

```toml
[dependencies]
rust_decimal = "1"
```

```rust
use rust_decimal::Decimal;
use zirbana_accounts::{Observation, Operation, ProviderError};
use zirbana_compute::machines::Machine;
use zirbana_compute::machines::hostinger::Account;

pub async fn enlarge(account: &Account, machine: &Observation<Machine>, price: &str, most: Decimal) -> Result<Option<Operation>, ProviderError> {
    let upgrade = account.estimate_upgrade(machine, price).await?;
    let due = upgrade.estimate.amount(upgrade.estimate.amount_due).filter(|due| *due <= most);
    match due {
        Some(_) => account.upgrade(&upgrade, None).await.map(Some),
        None => Ok(None),
    }
}
```

- `estimate_upgrade` buys nothing. `amount_due` is what Hostinger charges for the order, with tax and the credit for the rest of the term
- `upgrade` orders what was estimated and charges the payment method. It is refused once the server has another plan than at the estimate
- `upgrade` without an answer leaves no trace until it is paid. Look at the invoices in hPanel before you estimate and order it again
- Personal offers in hPanel do not count for either

What a stop proves, and what can go wrong with a server:
- `Off` and `Cut` send the same `stop`. `Stopped` is all the proof Hostinger gives
- Hostinger does not say whether a stop waits for the guest, or what it does when a host fails
- Servers that Hostinger suspended after an abuse report are `Unknown`. Its support alone starts them again, and can do so at any time
- Backups, snapshots and other actions lock a server. Changes are refused with the name of that action, and `fence` waits for its end
- `rebuild`, or an installation in hPanel, puts another system under the same ID. Compare the SSH host key before you trust what is on it
- Hostinger reports neither the health of a host nor planned maintenance

### [07.3]-[DIGITALOCEAN]

- Snapshots, backups and resizes lock a Droplet. A power change is refused with the name of that action, and `fence` waits for its end
- Detach the volumes of the former Droplet before another one uses them. DigitalOcean does not say whether writes can reach them after `power_off`
- `Compute::health` reports when a spot Droplet is taken back. Migrations to another host are announced by email and to the guest alone

### [07.4]-[INCUS_CLUSTERS]

- `Project::member` selects the cluster member for new instances and volumes
- Instances keep their identity when the cluster moves them. Their `location` names the present member
- Instances on a member that does not answer can still run, and can be neither read nor stopped. `fence` ends as `Unproven` and names the member
- Cut the power of such a host by other means. `Compute::health` reports it apart from its guest
- Cluster healing starts instances anew while a former copy can still run. `Recovery::FormerHost` names a member that can have one, and `fence` waits
- That is the member the instance left first, until its host has restarted, and then any member that does not answer
- `Frozen` is `Paused` and proves nothing, as snapshots on some storage drivers freeze an instance for a moment. `fence` stops it
- Incus calls an instance `Stopped` until its start has ended. Its condition is `Ready` once no operation on it is left
- With `boot.autostart`, a stopped instance starts again with the daemon of its member
- Ephemeral instances are deleted by a stop. `Off` and `Cut` refuse them, and `remove` stops and deletes them

### [07.5]-[INCUS_SNAPSHOTS]

`InstanceSnapshot` holds a whole instance as it was, and goes with it. Its image stays, and is captured while the instance runs:

```rust
use std::time::Duration;

use uuid::Uuid;
use zirbana_accounts::incus::Project;
use zirbana_accounts::{ObjectReference, Observation, ProviderError, Supplier};
use zirbana_compute::disks::{Image, ImageRequest};
use zirbana_compute::machines::Machine;
use zirbana_compute::machines::incus::snapshots::{InstanceSnapshot, SnapshotRequest};

pub async fn capture(project: &Project, machine: &Observation<Machine>, owner: Uuid) -> Result<ObjectReference, ProviderError> {
    let (snapshots, images): (&dyn Supplier<InstanceSnapshot>, &dyn Supplier<Image>) = (project, project);
    let request = SnapshotRequest { machine, .. };
    let (_, snapshot) = snapshots.order(&request, owner, None, Duration::from_mins(2)).await?;
    let request = ImageRequest { machine, snapshot: snapshot.name.as_deref() };
    let (image, _) = images.order(&request, owner, None, Duration::from_mins(30)).await?;
    Ok(image)
}
```

- `ImageRequest { machine, .. }` captures the machine itself, which has to be stopped
- `ImageRequest::snapshot` names a snapshot of the machine. Suppliers without such snapshots refuse it before an order
- `Restore` puts the disk, the instance or its running state back from a snapshot. The instance has to be stopped

## [08]-[MACHINES_OF_ANOTHER_COMPANY]

Order at a company that has no feature here through `Kind` and an account type of your own. This adds machines to the `Harbor` of the [accounts package](../accounts/README.md#06-add_a_supplier) and stands in the same file:

```toml
[dependencies]
async-trait = "0.1"
serde = { version = "1", features = ["derive"] }
serde_json = "1"
```

```rust
use serde::Deserialize;
use serde_json::{Value, json};
use uuid::Uuid;
use zirbana_accounts::{Kind, Observation, Operation, Owner, ProviderError};
use zirbana_compute::hardware::Hardware;
use zirbana_compute::machines::{Change, Machine, Power, PowerState};

#[derive(Debug, PartialEq, Eq)]
pub struct Berth {
    pub image: String,
}

#[derive(Debug, Clone, Deserialize)]
pub struct Moored {
    name: String,
    uid: String,
    owner: Option<Owner>,
    size: String,
    is_running: bool,
}

impl Kind<Harbor> for Machine {
    type Native = Moored;

    const ENDPOINT: &'static str = "machines";

    fn observe(_: &Harbor, native: Moored, (): &()) -> Result<Observation<Self>, ProviderError> {
        let Moored { name, uid, owner, size, is_running } = native;
        let power = if is_running { PowerState::Running } else { PowerState::Stopped };
        let machine = Self { state: power.to_string(), power, size: Some(size), hardware: Hardware::default(), .. };
        Ok(Observation::new(name, uid, owner, power.into(), machine))
    }

    fn order(_: &Harbor, request: &Self::Request<'_>, owner: Uuid) -> Result<Option<Value>, ProviderError> {
        let Berth { image } = request.launch::<Berth>(HARBOR)?;
        Ok(Some(json!({ "owner": owner, "size": request.order.size.name(HARBOR)?, "image": image, "user_data": request.login.user_data(request.port) })))
    }

    async fn apply(harbor: &Harbor, found: &Observation<Self>, change: &Self::Change<'_>, _: Uuid) -> Result<Operation, ProviderError> {
        let stated = match change {
            Change::Power(power) => json!({ "is_running": *power == Power::On }),
            Change::Resize(size) => json!({ "size": size.name(HARBOR)? }),
            Change::Retain(_) => return Err(HARBOR.refuse(&found.identity.id, "it deletes the disk with the machine")),
        };
        harbor.change("machines", &found.identity.id, &stated).await
    }
}
```

`&Harbor` is now a `&dyn Supplier<Machine>`, which takes a `MachineOrder` with a `Berth` as its `launch`, and every change above. Disks and addresses work the same way with `Kind<Harbor> for Disk` and `Address`.

Set `Attachment::device` where you observe a disk, or no guest can find it. Say in `Kind::capabilities` how large the unit is in which a disk grows, and whether you sell IOPS and throughput apart from it.

When the disks of a listing need a second read, such as the machines that hold them, make it in `Kind::related`. It runs once for all rows, and `observe` gets what it read. If it fails, `observe` gets the default of `Kind::Related` and the listing ends with the error, so return what the row itself tells and leave the rest unknown.

- Any type with `Debug` and `PartialEq` can be `launch`
- `Request::launch` refuses the settings of another company
- State the whole request in `Kind::order`. A plan then meets every refusal before the order
- `LoginKey::user_data` writes the login, its key and the SSH port for cloud-init
- Refuse a login the image has for a service, such as `backup`, before the order. cloud-init leaves that account as it is, without a login
- Report the disks of a machine in `Machine::disks`, which is empty by default, or nothing can tell what its removal deletes
- Report a boot disk without an `id` where it always goes with its machine. `Change::Retain` then refuses to keep it before a request
- If a removal deletes disks, call `disks::check_exclusive` in `Kind::check_removal`. It refuses disks that others own or use
- If disks carry the mark of the order of their machine, begin `Kind::mark` with `disks::mark`, which marks these first
- Report `PowerState::Stopped` only when the company has taken the server from its host, as `fence` relies on it
- Report `ShutDown` for a server that ended by itself and keeps its host
- List the addresses of the primary interface first, as `Machine::address` takes the first one that can be dialed
- List that interface first too, as a reserved address goes there unless its `Placement` names another
- Set `Machine::recovery` for a server that a group or the company itself starts again
- Set `Machine::lifecycle` if a stop erases local disks, or if only its deletion ends a server
- Implement `Compute` to hand out disks, snapshots, images and addresses beside the machines. Name them in `suppliers`
- Health, logins and lost purchases have defaults in `Compute`

### [08.1]-[OFFERS_AND_QUOTAS]

`Catalog` brings prices and quotas of the same company. This one publishes one size with its price, and a limit on machines:

```toml
[dependencies]
rust_decimal = "1"
zirbana-costs = { git = "https://github.com/bsamiee/zirbana", rev = "<revision>" }
```

```rust
use jiff::Timestamp;
use rust_decimal::Decimal;
use zirbana_accounts::Scope;
use zirbana_accounts::quotas::{Quota, QuotaScope, ServiceLimit};
use zirbana_compute::machines::MachineOrder;
use zirbana_compute::offers::{Catalog, Offer};
use zirbana_costs::Partial;
use zirbana_costs::prices::{Measure, Product, Quantity, Tier, UnitPrice};

#[async_trait]
impl Catalog for Harbor {
    async fn offers(&self, _: Option<&MachineOrder>, _: Timestamp) -> Result<Vec<Offer>, ProviderError> {
        let tier = Tier { from: Decimal::ZERO, amount: Decimal::new(12, 3), .. };
        let unit_price = UnitPrice::listed(Measure::Gibibyte, [(tier, "EUR", "hour")]);
        let estimate = Product { name: "small".to_owned(), unit_price, .. }.price(Quantity::ONE);
        Ok(vec![Offer { provider: HARBOR, name: "small".to_owned(), hardware: Hardware::default(), storage: None, locations: [].into(), estimate, .. }])
    }

    async fn quotas(&self, _: &MachineOrder, at: Timestamp) -> Result<Partial<Quota>, ProviderError> {
        let scope = QuotaScope { provider: self.provider(), account: "harbor".to_owned(), region: None };
        Ok(scope.quota("machines", ServiceLimit { value: Some(10), used: Some(3) }, Some(1), at)?.into())
    }
}
```

- `offers` gets the order when somebody asks about one machine, with its size and what it is launched from, and `None` for the whole catalog
- `quotas` is what the machine itself counts against. Collect the results of its limits into a `Partial`, which keeps each failure as a gap
- `UnitPrice::listed` reads the tiers and the unit of a price list. Its first argument says what the list means by `GB`
- Implement [`PriceList`](../costs/README.md#04-prices) for a list with many products and select from it with `Partial::of`
- Override `quote` once the company sells disks, snapshots, images or addresses. `Quote::new` takes the reading of the price and that of the limits
- Override `launch_orders` if it bills the boot disk or the public address of a server beside it. `offer` then prices and counts them too
