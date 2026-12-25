# [COMPUTE]

`zirbana-compute` orders and manages servers, disks, snapshots, images and reserved addresses at AWS, Azure, Google Cloud, DigitalOcean, Hostinger and Incus. Before an order, it reads what a size costs, where it is offered and how many your quota still allows.

Each kind has the operations of [`zirbana-accounts`](../accounts/README.md), which also says how to sign in and what to do after a lost reply. [Machines](../../../docs/design/machines.md) describes what a Zirbana deployment does with them. The package needs the nightly Rust of [`rust-toolchain.toml`](../../../rust-toolchain.toml).

## [01]-[ORDER_A_MACHINE]

```toml
[dependencies]
tokio = { version = "1", features = ["time"] }
uuid = "1"
zirbana-accounts = { version = "0.0.0", features = ["digitalocean"] }
zirbana-compute = { version = "0.0.0", features = ["digitalocean"] }
```

This function buys a server and waits up to five minutes until it runs.

```rust
use tokio::time::{Duration, sleep};
use uuid::Uuid;
use zirbana_accounts::digitalocean::{Client, Team};
use zirbana_accounts::{Observation, ProviderError, Supplier};
use zirbana_compute::machines::{BootDisk, Machine, PowerState, Request, Size, digitalocean};

pub async fn builder(token: &str, public_key: &str, owner: Uuid) -> Result<Option<Observation<Machine>>, ProviderError> {
    let team = Team::new(Client::connect(token)?, Some("fra1".to_owned()));
    let machines: &dyn Supplier<Machine> = &team;
    let size = Size::Named("s-1vcpu-1gb".to_owned());
    let launch = digitalocean::Launch { image: "debian-13-x64".to_owned(), vpc: None, subnet: None, ipv6: false, user: "deploy".to_owned() }.into();
    let request = Request { name: "builder", size: &size, boot: BootDisk::default(), network: None, public_key, port: None, launch: &launch };
    if let Err(error) = machines.create(request, owner).await
        && error.rejected()
    {
        return Err(error);
    }
    for _ in 0..60 {
        match machines.made(&request, owner).await? {
            Some(machine) if machine.observed.power == PowerState::Running => return Ok(Some(machine)),
            _ => sleep(Duration::from_secs(5)).await,
        }
    }
    Ok(None)
}
```

Save `owner` before the call, and use a new one for each server. The Droplet has the tag `owning-request:<owner>`, so after a crash `made` finds it. Do not order again while it finds nothing: DigitalOcean would sell a second server. After `None`, look for the tag in the console.

Log in with `public_key` as the `user` of the launch settings, who has `sudo` without a password. On Hostinger the key is for `root`. `port` moves SSH from the port of the image to another one at the first boot. Hostinger refuses it without a `Launch::post_install_script`, which has to set it. SSH answers some time after the machine runs. When a machine will never start, `failure` states why.

## [02]-[PROVIDERS]

Each provider is a feature. No feature is on by default.

| [INDEX] | [FEATURE]      | [ACCOUNT]                      | [DISKS_AND_IMAGES] | [ADDRESSES] | [PRICES] | [QUOTAS] |
| :-----: | :------------- | :----------------------------- | :----------------: | :---------: | :------: | :------: |
|  [01]   | `aws`          | `aws::Account`                 |        Yes         |    IPv4     |   Yes    |   Yes    |
|  [02]   | `azure`        | `azure::Subscription`          |        Yes         | IPv4, IPv6  |   Yes    |   Yes    |
|  [03]   | `digitalocean` | `digitalocean::Team`           |        Yes         | IPv4, IPv6  |   Yes    |   Yes    |
|  [04]   | `google`       | `google::Project`              |        Yes         |    IPv4     |   Yes    |   Yes    |
|  [05]   | `hostinger`    | `machines::hostinger::Account` |         No         |     No      |   Yes    |    No    |
|  [06]   | `incus`        | `incus::Project`               |        Yes         |     No      |    No    |   Yes    |

AWS orders of machines, disks, snapshots and addresses are tested against the emulator Moto. All other providers, and images on AWS, rest on the answers in their published API references. No order was ever sent to a real account, so try yours with the smallest size first.

Credentials need these rights to do everything here:

| [INDEX] | [PROVIDER]   | [RIGHTS]                                                                                                          |
| :-----: | :----------- | :---------------------------------------------------------------------------------------------------------------- |
|  [01]   | AWS          | `ec2:Describe*`, `ec2:CreateTags` and the EC2 actions of the changes you use                                      |
|  [02]   | AWS          | For offers `pricing:GetProducts`, for quotas `servicequotas:GetServiceQuota` and `GetAWSDefaultServiceQuota`      |
|  [03]   | Azure        | `Contributor` on the resource group, `Reader` on the subscription                                                 |
|  [04]   | Google Cloud | `roles/compute.instanceAdmin.v1`, for addresses also `roles/compute.publicIpAdmin`                                |
|  [05]   | Google Cloud | For quotas of newer machine families `roles/monitoring.viewer`                                                    |
|  [06]   | DigitalOcean | Token with full access, or the scopes of each kind with `tag`, `account`, `actions`, `limits`, `sizes`, `regions` |
|  [07]   | Hostinger    | Any API token. It can buy whatever its user can                                                                   |
|  [08]   | Incus        | Certificate for the project. A restricted one suffices                                                            |

On Google Cloud, the APIs of Compute Engine, Cloud Billing and Cloud Monitoring must be enabled in the project.

## [03]-[ORDERS]

Every `create` can cost money, except on Incus. So can `Resize` and `Grow`, and on Hostinger `upgrade` and `set_renewal`. Reserved addresses are billed while no machine uses them. Nothing compares an order with its price or your quota, so read the [offer](#05-offers_and_quotas) first.

- `Machine` takes a size, a boot disk, a network and the `Launch` settings of its provider
- `Disk` takes a size, and if you want a kind and a snapshot to copy. Empty ones are raw devices without a filesystem
- `Snapshot` copies one disk as it is at that moment. What the guest has not written yet is missing
- `Image` copies the boot disk of a stopped machine, and is refused for any other
- `Address` takes a family. DigitalOcean assigns a new IPv4 address to `Request::machine`, and no other provider reads that field

Boot disks take a size and kind on AWS, Azure and Google Cloud, and a size on Incus. DigitalOcean and Hostinger refuse both, as the plan fixes the disk. Sizes are names from the catalog. Incus takes `Size::Limits` with processors and memory.

## [04]-[CHANGES]

| [INDEX] | [RESOURCE]          | [CHANGE]           | [NEEDS]                                            | [NOT_OFFERED_BY]               |
| :-----: | :------------------ | :----------------- | :------------------------------------------------- | :----------------------------- |
|  [01]   | `Machine`           | `Power::On`, `Off` |                                                    |                                |
|  [02]   | `Machine`           | `Power::Cut`       |                                                    | Hostinger                      |
|  [03]   | `Machine`           | `Resize`           | Stopped machine                                    | Hostinger, which has `upgrade` |
|  [04]   | `Machine`           | `Retain`           | Disks nobody else owns                             | DigitalOcean, Hostinger        |
|  [05]   | `Disk`              | `Grow`             | Larger size than now                               | Hostinger                      |
|  [06]   | `Disk`              | `Attach`, `Detach` | Disk that no other machine holds                   | Hostinger                      |
|  [07]   | `Address`           | `Assign`, `Move`   | Unassigned address, except on AWS and DigitalOcean | Hostinger, Incus               |
|  [08]   | `Snapshot`, `Image` | None               |                                                    |                                |

`Power::Off` asks the guest to stop, and `Power::Cut` does not wait for it. A cut can lose what the guest has not written. On AWS and Google Cloud, any stop erases the local SSDs of the machine. `Detach` does not look into the guest either, so unmount the disk there first. After `Grow`, extend the partition and filesystem in the guest.

To retire a machine, send `Power::Off` until it is `Stopped`, choose what happens to its disks, and call `remove`. Machines that run are refused, and so are disks and addresses still in use. One that failed to start is removed as it is. So is one with `Machine::is_removed_running`: an Azure machine with an ephemeral boot disk, and an EC2 machine that boots from instance store or is a Spot one. Of these, only a Spot one with a persistent request can be stopped. EC2 and Azure ask the guest to shut down before they delete it, but do not promise that it finishes.

`Change::Retain` makes that choice. Without it, the boot disk stays on AWS, Azure and Google Cloud and costs money until you remove it. On DigitalOcean, Hostinger and Incus it is deleted with the machine. Disks you attached stay everywhere. `Retain` refuses to delete a disk with another owner or on another machine, and to keep the boot disk on Incus. Google Cloud changes one disk with each call. Repeat it until `compare` answers `Settled`.

- `PowerState::Halted` on Azure is off and still billed. The first `Power::Off` ends there, and a second one releases the machine
- `PowerState::Halted` on Incus means that the machine does not answer. Only `Power::Cut` ends it
- `Power::On` resumes a suspended machine
- DigitalOcean bills a stopped Droplet like a running one. Only removal ends that
- Where `Address::moves_directly` is false, unassign an address before you assign it. It answers nowhere in between
- Except on DigitalOcean, an assigned address replaces the one the machine was launched with. Connections to that one end

## [05]-[OFFERS_AND_QUOTAS]

This function says whether one more machine of a size can be ordered. It also needs `jiff = "1"`.

```rust
use jiff::Timestamp;
use zirbana_accounts::ProviderError;
use zirbana_compute::machines::Size;
use zirbana_compute::offers::Catalog;

pub async fn can_order(account: &dyn Catalog, size: &Size) -> Result<bool, ProviderError> {
    let now = Timestamp::now();
    let offer = account.offer(size, now).await?;
    let quotas = account.quotas(size, now).await?.into_iter().collect::<Result<Vec<_>, _>>()?;
    Ok(!offer.is_unavailable() && quotas.iter().all(|quota| quota.used + quota.required <= quota.limit))
}
```

`Offer::prices` are public prices on demand for Linux. Boot disk, public address and traffic are not in them, except where the plan includes them, nor is a discount of your account. `storage_prices` reads the rate of a disk per GiB on AWS, DigitalOcean and Google Cloud.

- `warnings` and `price_warnings` name each fact the provider left out. No price and a warning is not free of charge
- `Availability::Offered` says that the size is sold there, and not that a server is free at this moment
- Quotas that the provider reports in part are errors within the list. Hostinger reports none and refuses the call
- Google Cloud samples the use of newer machine families, and `Quota::observed` says when. Later machines are missing
- `reservations` reads free capacity reservations on AWS and Google Cloud. From others, an empty list says nothing
- Hostinger prices are prepaid terms without VAT, with the price of the first term in `first_amount`
- Google Cloud needs a zone. Sizes without a public price on demand are listed there without one, as are some on Azure

## [06]-[SURVEY]

`survey` reads all kinds of an account at once and says who holds each object. Use it before you adopt anything. It changes nothing.

```rust
use zirbana_accounts::{Declaration, Records};
use zirbana_compute::inventory::{Compute, Declared, Inventory};
use zirbana_compute::machines::{Change, Size};

pub async fn review(account: &dyn Compute, records: &Records, machine: &str, size: &Size) -> Inventory {
    let machines = vec![Declaration { id: machine, changes: vec![Change::Resize(size)] }];
    account.survey(records, &Declared { machines, ..Declared::default() }).await
}
```

`Records` holds the objects and orders you know. `Inventory` prints one line for each object with its holder, and what your declaration changes on it. `failures` lists what could not be read, and `absent` the IDs that do not exist.

## [07]-[PROVIDER_DETAILS]

AWS:
- New boot disks and volumes are encrypted, and new instances accept version 2 of the metadata service alone
- Without `Launch::public_ip`, the subnet decides whether an instance gets a public address
- Removing a machine of a persistent Spot request cancels it first, or EC2 launches another. This needs `ec2:CancelSpotInstanceRequests`
- Fleets and Auto Scaling groups replace a machine you remove. End the fleet, or detach the machine from its group, before you remove it
- Removed images leave their snapshots, which are billed until you remove them too

Azure:
- `Subscription::group` is needed to create. Reads and changes work in any group of the subscription
- Machines on a `NetworkAttachment` get a public address unless `Launch::private` is true. It is deleted with them
- Images need an x64 machine that you generalized in the guest, which never starts again, and launched with `Security::Standard`
- Without `Launch::security`, Azure chooses Trusted Launch where image and size allow it. No image can be taken of such a machine
- To assign an address to one of many IP configurations, name the full ID of that configuration as the interface

Google Cloud:
- Machines take their SSH key from metadata. Organizations that enforce OS Login refuse the order
- Machines with GPUs, TPUs or much local SSD, bare metal and H4D stop for host maintenance. Others are moved while they run

DigitalOcean:
- New Droplets start `root` with an expired password, which refuses every command over SSH. Name another `Launch::user`
- Reserved addresses record no owner. Keep the IP that `create` returns, as nothing finds it again

Hostinger:
- Orders buy a subscription that renews. Without `Launch::payment_method`, they charge the default one of the account
- `Account::quote` reads the amount and term of a price before you order it
- `status` does more than read: once an order is paid, it sends the setup. Ask it until it is `Finished`
- `Progress::Awaiting` means that the order is unpaid, or that its setup failed and has to be finished in hPanel. Do not order again
- After a lost reply, `awaiting_setup` lists the servers bought since a time. `set_up` completes the one you choose
- `remove` turns off the renewal. The server runs until its paid term ends
- `rebuild`, `restore_snapshot` and `restore_backup` overwrite the server. It keeps one snapshot, which `take_snapshot` replaces if you name it

Incus:
- IDs of volumes are `<pool>/<name>`. State a pool in `Project::new` to create one
- Volumes of kind `filesystem` are attached with `disks::incus::mount`, which takes the path in the guest
- Volumes with snapshots are not removed. Remove the snapshots first
- Regions are cluster members. New machines and volumes start on the one you select
- Snapshots from before you adopted a machine restore with `Restore::Disk` alone, which needs Incus 6.0.6
