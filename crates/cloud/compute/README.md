# [COMPUTE]

`zirbana-compute` orders and manages servers, disks, snapshots, images and reserved addresses at AWS, Azure, Google Cloud, DigitalOcean, Hostinger and Incus. Before an order, it reads what a size costs and how many your quota still allows.

Every kind has the operations of [`zirbana-accounts`](../accounts/README.md): find, create, adopt, change and remove. That package also says how to sign in. This one needs the nightly Rust of [`rust-toolchain.toml`](../../../rust-toolchain.toml).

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

Save `owner` before the call, and use a new one for each server. The Droplet has the tag `owning-request:<owner>`, so after a crash `made` finds it. Do not order again while it finds nothing: DigitalOcean would sell a second server. After `None`, look for the tag in the console. [Lost replies](../accounts/README.md#04-lost_replies) has the rule for each supplier.

Log in with `public_key` as the `user` of the launch settings, who has `sudo` without a password. On Hostinger the key is for `root`. `port` moves SSH to another port at the first boot, which on Hostinger takes a `Launch::post_install_script` of yours. SSH answers some time after the machine runs.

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
|  [02]   | AWS          | For offers `pricing:GetProducts`, for quotas `servicequotas:GetServiceQuota` and `GetAWSDefaultServiceQuota`      |
|  [03]   | Azure        | `Contributor` on the resource group, `Reader` on the subscription                                                 |
|  [04]   | Google Cloud | `roles/compute.instanceAdmin.v1`, for addresses also `roles/compute.publicIpAdmin`                                |
|  [05]   | Google Cloud | For quotas of newer machine families `roles/monitoring.viewer`                                                    |
|  [06]   | DigitalOcean | Token with full access, or the scopes of each kind with `tag`, `account`, `actions`, `limits`, `sizes`, `regions` |
|  [07]   | Hostinger    | Any API token. It can buy whatever its user can                                                                   |
|  [08]   | Incus        | Certificate for the project. A restricted one suffices                                                            |

On Google Cloud, the APIs of Compute Engine, Cloud Billing and Cloud Monitoring must be enabled in the project.

## [03]-[PRICE_AND_QUOTA]

`create`, `Resize` and `Grow` cost money, and nothing compares them with a price or your quota. This function says whether one more machine of a size can be ordered. It also needs `jiff = "1"`.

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

`Offer::prices` are public prices on demand for Linux. Boot disk, public address, traffic and discounts of your account are not in them. `is_unavailable` says that an order would fail. `notes` and `price_warnings` name what the provider left out, so an offer without a price is not free of charge. Hostinger sells prepaid terms and reports no quotas.

## [04]-[CHANGES]

- `Power::Off` asks the guest to stop. `Power::Cut` does not wait for it and can lose what it has not written
- `Resize` needs a stopped machine. On AWS and Google Cloud, any stop erases the local SSDs
- `Grow` enlarges a disk. Extend partition and filesystem in the guest afterwards
- `Attach` and `Detach` move a disk. Unmount it in the guest before you detach it
- `Assign` and `Move` give a reserved address to a machine. Except on DigitalOcean, it replaces the address the machine was launched with
- `Snapshot` copies a disk, `Image` the boot disk of a stopped machine. New disks are raw devices without a filesystem

On Azure, a stopped machine can still be billed as `PowerState::Halted`. A second `Power::Off` releases it. DigitalOcean bills a stopped Droplet until you remove it.

To retire a machine, send `Power::Off` until it is `Stopped`, choose what happens to its disks with `Change::Retain`, and call `remove`. Without `Retain`, the boot disk stays on AWS, Azure and Google Cloud and costs money. On DigitalOcean, Hostinger and Incus it is deleted with the machine. Disks you attached stay everywhere.

- Machines with `Machine::is_removed_running`, such as EC2 Spot machines, are removed while they run
- Removing a machine of a persistent Spot request also cancels the request, which needs `ec2:CancelSpotInstanceRequests`
- Fleets and Auto Scaling groups replace a machine you remove. End the fleet or detach the machine first

## [05]-[EXISTING_MACHINES]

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

`Records` holds the objects and orders you know. `Inventory` prints one line for each object with its holder, and what your declaration changes on it.

## [06]-[PROVIDER_DETAILS]

- Azure: images need a machine that you generalized in the guest, which never starts again, and launched with `Security::Standard`
- Azure: machines on a `NetworkAttachment` get a public address unless `Launch::private` is true
- AWS: without `Launch::public_ip`, the subnet decides about a public address. Removed images leave their snapshots, which are billed
- Google Cloud: a reserved IPv6 address is a /96 range of one subnet, which needs external IPv6. State the subnet and who uses the range with `AddressFamily::Ipv6(Some(SubnetRange { .. }))`, or pass the machine it is for
- Google Cloud: `Unassign` of an IPv6 range leaves the network interface with IPv4 alone. An interface with IPv6 alone keeps its range as long as the machine exists
- Google Cloud: organizations that enforce OS Login refuse the order, as machines take their SSH key from metadata
- DigitalOcean: name a `Launch::user` other than `root`, whose expired password refuses every command over SSH
- DigitalOcean: reserved addresses record no owner, so store the IP that `create` returns
- Incus: volumes of kind `filesystem` are attached with `disks::incus::mount`, which takes the path in the guest

Hostinger sells a subscription that renews and charges the default payment method. `status` does more than read: once an order is paid, it sends the setup, so ask it until it is `Finished`. `Progress::Awaiting` means that the order is unpaid, or that you have to finish its setup in hPanel. Do not order again. `remove` turns off the renewal, and the server runs until its term ends. `rebuild` and both kinds of `restore` overwrite the server.
