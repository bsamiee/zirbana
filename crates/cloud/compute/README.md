# [COMPUTE]

`zirbana-compute` orders and manages servers, disks, snapshots, images and reserved addresses at AWS, Azure, Google Cloud, DigitalOcean, Hostinger and Incus. Before an order, it reads what a machine, disk, snapshot, image or address costs and how many your quota still allows.

Every kind has the operations of [`zirbana-accounts`](../accounts/README.md): find, create, adopt, change and remove. That package also says how to sign in. This one needs the nightly Rust of [`rust-toolchain.toml`](../../../rust-toolchain.toml).

## [01]-[ORDER_A_MACHINE]

```toml
[dependencies]
tokio = { version = "1", features = ["time"] }
uuid = "1"
zirbana-accounts = { git = "https://github.com/bsamiee/zirbana", rev = "<revision>", features = ["digitalocean"] }
zirbana-compute = { git = "https://github.com/bsamiee/zirbana", rev = "<revision>", features = ["digitalocean"] }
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
    let launch = digitalocean::Launch { image: "debian-13-x64".to_owned(), vpc: None, subnet: None, ipv6: false, user: "deploy".to_owned() };
    let request = Request { name: "builder", size: &size, boot: BootDisk::default(), network: None, public_key, port: None, launch: &launch };
    if let Err(error) = machines.create(request, owner).await
        && error.is_rejected()
    {
        return Err(error);
    }
    for _ in 0..60 {
        match machines.recover(&request, owner).await? {
            Some(machine) if machine.observed.power == PowerState::Running => return Ok(Some(machine)),
            _ => sleep(Duration::from_secs(5)).await,
        }
    }
    Ok(None)
}
```

Save `owner` before the call, and use a new one for each server. The Droplet has the tag `owning-request:<owner>`, so after a crash `recover` finds it. Do not order again while it finds nothing: DigitalOcean would sell a second server. After `None`, look for the tag in the console. [Lost replies](../accounts/README.md#04-lost_replies) has the rule for each supplier.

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
|  [02]   | AWS          | For offers `pricing:GetProducts`, for quotas `servicequotas:ListServiceQuotas` and `ListAWSDefaultServiceQuotas`  |
|  [03]   | Azure        | `Contributor` on the resource group, `Reader` on the subscription                                                 |
|  [04]   | Google Cloud | `roles/compute.instanceAdmin.v1`, for addresses also `roles/compute.publicIpAdmin`                                |
|  [05]   | Google Cloud | For quotas of newer machine families `roles/cloudquotas.viewer` and `roles/monitoring.viewer`                     |
|  [06]   | DigitalOcean | Token with full access, or the scopes of each kind with `tag`, `account`, `actions`, `limits`, `sizes`, `regions` |
|  [07]   | Hostinger    | Any API token. It can buy whatever its user can                                                                   |
|  [08]   | Incus        | Certificate for the project. A restricted one suffices                                                            |

On Google Cloud, the APIs of Compute Engine, Cloud Billing, Cloud Quotas and Cloud Monitoring must be enabled in the project. A project with OS Login also needs that API, and `roles/compute.osAdminLogin` for `sudo`.

## [03]-[PRICE_AND_QUOTA]

`create`, `Resize` and `Grow` cost money, and nothing compares them with a price or your quota. This function says whether one more machine of a size can be ordered.

```toml
[dependencies]
futures = "0.3"
jiff = "1"
```

```rust
use futures::TryStreamExt;
use jiff::Timestamp;
use zirbana_accounts::ProviderError;
use zirbana_compute::machines::Size;
use zirbana_compute::offers::Catalog;
use zirbana_compute::quotas::{Order, charges};

pub async fn can_order(account: &dyn Catalog, size: &Size) -> Result<bool, ProviderError> {
    let now = Timestamp::now();
    let offer = account.offer(size, now).await?;
    let quotas = account.quotas(Order::Machine(size), now).try_collect::<Vec<_>>().await?;
    let reservations = account.reservations(size, now).await?;
    let charges = charges([(size.to_string(), quotas.as_slice(), reservations.as_slice())]);
    Ok(!offer.is_unavailable() && charges.iter().all(|charge| charge.required.values().sum::<u64>() <= charge.remaining))
}
```

`Order` also stands for a disk, a snapshot, an image or an address, in `quotas` and in `Catalog::estimate`. `offering` reads offer, quotas and reservations of a machine at once and names in `Offer::notes` what it could not read.

`charges` adds up all orders you give it. A machine that a free slot of a reservation fits takes the slot, and only the quotas that the reservation does not already fill. An order reads no quota where the supplier publishes none, such as for snapshots at DigitalOcean. A kind of disk or machine whose quota is unknown is an error, never an empty answer.

`Estimate` holds public prices on demand for Linux, without tax, traffic and the discounts of your account. `prices` are what the supplier's list names for the order, `warnings` what the list leaves out. `total` is the one price of the order, and `None` as soon as a part is missing:
- Disks with IOPS or throughput of their own, Hyperdisks and Ultra disks show the price of their capacity alone
- Snapshots and images are billed by the bytes they store, so their price is one per GiB or GB
- Reserved addresses at DigitalOcean are free while a Droplet has them, and Google Cloud lists one rate in use and one without a machine

A machine's estimate contains its boot disk only at DigitalOcean and Hostinger, where `Catalog::boot_disk` returns `None`. AWS, Azure and Google Cloud bill the disk beside the machine. There it returns the order to price, or the reason why the disk has no price yet: without a size it takes that of its image. `is_unavailable` says that an order would fail. Hostinger sells prepaid terms and reports no quotas, and Incus has no prices.

Each account reads price lists, sizes and limits once and keeps them. Open a new account for a new answer.

## [04]-[CHANGES]

- `Power::Off` asks the guest to stop. `Power::Cut` does not wait for it and can lose what it has not written
- `Resize` needs a stopped machine. A stop erases the local SSDs of a machine whose `ephemeral_data` is true, and empties the temporary disk of an Azure size with `temporary_disk`
- `machines::Capabilities::resizes` is false for Hostinger, which sells a larger plan as an order of its own. `compare` then refuses `Resize`
- `Grow` enlarges a disk. Extend partition and filesystem in the guest afterwards
- `Attach` and `Detach` move a disk. Unmount it in the guest before you detach it
- `Placement::accepts` compares the disk identity and location with the target and its occupied slots. Use it before stopping a source server
- `Attachment::device` holds serials and Linux links of a block disk in the guest. Use a link if the guest or provider omits the serial
- `Assign` and `Move` give a reserved address to a machine. Except on DigitalOcean, it replaces the address the machine was launched with
- `Address::replaces` names the address of the launch while Azure has yet to remove it. `compare` asks for the change again until it is gone
- `addresses::Change::between` lists the changes that move an address: one on AWS and DigitalOcean, two on Azure and Google Cloud
- `Placement::interface` names the place on the machine. For a disk it is the whole name of the device, as `data/logs` is another one than `data`
- For an address it is a network interface, or on Azure one IP configuration of it. Leave it out for the primary interface
- `Snapshot` copies a disk, `Image` the boot disk of a stopped machine. New disks are raw devices without a filesystem
- To copy a snapshot, pass its `ObjectReference` in `disks::Request`. Each provider calls `source` before creation to resolve a ready snapshot

A machine at Azure is `PowerState::Halted` and still billed after somebody shut it down from inside. `Power::Off` gives it back. DigitalOcean bills a stopped Droplet until you remove it.

To retire a machine, send `Power::Off` until it is `Stopped`, choose what happens to its disks with `Change::Retain`, and call `remove`. Without `Retain`, the boot disk stays on AWS, Azure and Google Cloud and costs money. On DigitalOcean, Hostinger and Incus it is deleted with the machine. Disks you attached stay everywhere.

- `Machine::address` picks the address to dial, public before private unless you name one
- `Machine::removal` says when a machine goes. EC2 Spot machines are `Running` when you remove them, and those of Hostinger stay until `TermEnd`
- Removing a machine of a persistent Spot request also cancels the request, which needs `ec2:CancelSpotInstanceRequests`
- Fleets and Auto Scaling groups replace a machine you remove. End the fleet or detach the machine first

## [05]-[EXISTING_MACHINES]

`survey` reads all kinds of an account at once and says who holds each object. Use it before you adopt anything. It changes nothing.

```rust
use zirbana_accounts::{Declaration, Records};
use zirbana_compute::inventory::{Compute, Declared, Inventory};
use zirbana_compute::machines::{Change, Size};

pub async fn review(account: &dyn Compute, records: &Records, machine: &str, size: &Size) -> Inventory {
    let machines = vec![Declaration::new(machine, [Change::Resize(size)])];
    account.survey(records, &Declared { machines, ..Declared::default() }).await
}
```

When you reclaim a marked machine, its disks with the same former mark must report a single attachment to that machine at the recorded slot. They receive the new mark too. On Azure this also covers the marked network card and address.

`Records` holds the objects and orders you know. `Inventory` prints one line for each object with its holder, and what your declaration changes on it.

## [06]-[PROVIDER_DETAILS]

- Azure: images need a machine that you generalized in the guest, which never starts again, and launched with `Security::Standard`
- Azure: machines on a `NetworkAttachment` get a public address unless `Launch::private` is true
- AWS: without `Launch::public_ip`, the subnet decides about a public address
- AWS: removed images take their snapshots along, which needs `ec2:DeleteSnapshot`. A snapshot that another image uses stays
- DigitalOcean: name a `Launch::user` other than `root`, whose expired password refuses every command over SSH
- DigitalOcean: reserved addresses record no owner, so store the IP that `create` returns
- Incus: volumes of kind `filesystem` are attached with `disks::incus::mount`, which takes the path in the guest

At Google Cloud:
- With OS Login in a project, `create` adds the key to the profile of the signed-in account, where it stays
- `Launch::user` has no effect there, and `Compute::user` names the login
- `Compute::key_authority` distinguishes guest keys from keys in instance metadata. It fails if required project metadata is unreadable
- OS Login, inherited project keys and expiring keys return `KeyAuthority::Shared` and stay under provider control
- `Compute::place_key` adds or removes one key in instance metadata, preserves other entries and refuses changes to shared keys
- Regional disks and global addresses have their resource path as ID. `create` orders zonal disks and regional addresses
- Select the machine's zone to compare attachments. Machines in other zones keep their full paths to distinguish matching names
- Reserved IPv6 addresses are /96 ranges of a subnet with external IPv6. Pass the machine one is for, or state its subnet and user in `SubnetRange`
- `Unassign` of such a range leaves the interface with IPv4. An interface with IPv6 alone keeps its range as long as the machine exists

Hostinger sells a subscription that renews and charges the default payment method. `status` does more than read: once an order is paid, it sends the setup, so ask it until it is `Finished`. `Progress::Awaiting` means that the order is unpaid, or that you have to finish its setup in hPanel. Do not order again. `remove` turns off the renewal without a stop, and `status` is `Ending` while the server runs until its term ends. `rebuild` and both kinds of `restore` overwrite the server.

## [07]-[MACHINES_OF_ANOTHER_COMPANY]

Order at a company that has no feature here through `Kind` and an account type of your own. This adds machines to the `Harbor` of the [accounts package](../accounts/README.md#06-add_a_supplier) and stands in the same file:

```toml
[dependencies]
async-trait = "0.1"
serde = { version = "1", features = ["derive"] }
serde_json = "1"
```

```rust
use async_trait::async_trait;
use serde::Deserialize;
use serde_json::{Value, json};
use uuid::Uuid;
use zirbana_accounts::{Kind, Observation, Operation, Owner, ProviderError, Submission};
use zirbana_compute::hardware::Hardware;
use zirbana_compute::machines::{Change, Machine, Power, PowerState, Request};

#[derive(Debug, PartialEq, Eq)]
pub struct Berth {
    pub image: String,
}

#[derive(Deserialize)]
struct Native {
    name: String,
    uid: String,
    owner: Option<Owner>,
    size: String,
    is_running: bool,
}

#[async_trait]
impl Kind<Harbor> for Machine {
    type Native = Value;

    const ENDPOINT: &'static str = "machines";

    async fn observe(_: &Harbor, native: Value) -> Result<Observation<Self>, ProviderError> {
        let Native { name, uid, owner, size, is_running } = HARBOR.decode(native)?;
        let power = if is_running { PowerState::Running } else { PowerState::Stopped };
        let machine = Self { state: power.to_string(), power, size: Some(size), hardware: Hardware::default(), .. };
        Ok(Observation::new(name, uid, owner, true, machine))
    }

    async fn create(harbor: &Harbor, request: Request<'_>, owner: Uuid) -> Result<Submission, ProviderError> {
        let Berth { image } = request.launch::<Berth>(HARBOR)?;
        let stated = json!({ "owner": owner, "size": request.size.name(HARBOR)?, "image": image, "user_data": request.user_data("deploy") });
        harbor.order("machines", owner, &stated).await
    }

    async fn apply(harbor: &Harbor, found: &Observation<Self>, change: &Change<'_>, _: Uuid) -> Result<Option<Operation>, ProviderError> {
        let stated = match change {
            Change::Power(power) => json!({ "is_running": *power == Power::On }),
            Change::Resize(size) => json!({ "size": size.name(HARBOR)? }),
            Change::Retain(_) => return Err(HARBOR.refuse(&found.identity.id, "it deletes the disk with the machine")),
        };
        harbor.change("machines", &found.identity.id, &stated).await
    }
}
```

`&Harbor` is now a `&dyn Supplier<Machine>`, which takes `Request { launch: &Berth { .. }, .. }` and every change above. Disks and addresses work the same way with `Kind<Harbor> for Disk` and `Address`.

Set `Attachment::device` where you observe a disk, or no guest can find it. Say in `Kind::capabilities` how large the unit is in which a disk grows, whether one request moves an address from machine to machine, and whether a machine can be resized.

When the disks of a listing need a second read, such as the machines that hold them, override `Kind::discover` with `zirbana_accounts::observed_with`. It makes that read once for all rows. If the read fails, your function gets `None` for each row and the listing ends with the error, so return what the row itself tells and leave the rest unknown.

- Any type with `Debug` and `PartialEq` can be `launch`
- `Request::launch` refuses the settings or the network of another company, so call it before you send the order
- `Request::user_data` writes the login, its key and the SSH port for cloud-init
- Report the disks of a machine in `Machine::disks`, which is empty by default, or nothing can tell what its removal deletes
- For `survey` of a whole account, implement `Compute`

### [07.1]-[OFFERS_AND_QUOTAS]

`Catalog` and `Allowance` bring prices and quotas of the same company. This one publishes one size with its price, and a limit on machines:

```toml
[dependencies]
rust_decimal = "1"
zirbana-costs = { git = "https://github.com/bsamiee/zirbana", rev = "<revision>" }
```

```rust
use futures::stream::BoxStream;
use futures::{StreamExt, stream};
use jiff::Timestamp;
use rust_decimal::Decimal;
use zirbana_accounts::Scope;
use zirbana_compute::machines::Size;
use zirbana_compute::offers::{Catalog, Offer};
use zirbana_compute::quotas::{Allowance, Order, Quota, QuotaScope};
use zirbana_costs::prices::{Estimate, Measure, Price};

#[async_trait]
impl Catalog for Harbor {
    async fn offers(&self, _: Option<&Size>, _: Timestamp) -> Result<Vec<Offer>, ProviderError> {
        let price = Price::from_rate(HARBOR, Measure::Gibibyte, "small".to_owned(), (Decimal::new(12, 3), "EUR".to_owned()), "hour", "")?;
        let estimate = Estimate { prices: vec![price], ..Estimate::default() };
        Ok(vec![Offer { provider: HARBOR, name: "small".to_owned(), hardware: Hardware::default(), storage: None, locations: [].into(), estimate, .. }])
    }
}

impl Allowance for Harbor {
    fn quotas<'order>(&'order self, _: Order<'order>, at: Timestamp) -> BoxStream<'order, Result<Quota, ProviderError>> {
        let scope = QuotaScope { provider: self.provider(), account: "harbor".to_owned(), region: None };
        stream::iter([scope.quota("machines", Some(3), Some(10), Some(1), at)]).boxed()
    }
}
```

- `Price::from_rate` reads the unit of a price list. Its second argument says what the list means by `GB`
- Implement [`PriceList`](../costs/README.md#03-prices) for a list with many products and select from it with `Estimate::new`
- `estimate` prices machines from their offer. Override it once the company sells disks, snapshots, images or addresses by themselves
