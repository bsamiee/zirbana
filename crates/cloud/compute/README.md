# [COMPUTE]

`zirbana-compute` manages machines, disks, snapshots, images and reserved addresses. It reads machine offers with prices, quotas and reservations.

## [01]-[PROVIDERS]

Enable the features for the providers you use. The default build exposes `Machines`, `Disks`, `Images`, `Addresses` and their traits for use with custom implementations.

| [INDEX] | [FEATURE]      |           [MACHINES]           | [DISKS_AND_IMAGES] | [ADDRESSES] |    [OFFERS]    | [QUOTAS] |
| :-----: | :------------- | :----------------------------: | :----------------: | :---------: | :------------: | :------: |
|  [01]   | `aws`          |              Yes               |        Yes         |     Yes     |      Yes       |   Yes    |
|  [02]   | `azure`        |              Yes               |        Yes         |     Yes     |      Yes       |   Yes    |
|  [03]   | `digitalocean` |              Yes               |        Yes         |     Yes     |      Yes       |   Yes    |
|  [04]   | `google`       |              Yes               |        Yes         |     Yes     |      Yes       |   Yes    |
|  [05]   | `hostinger`    | Order, power, rebuild, upgrade |         No         |     No      |      Yes       |    No    |
|  [06]   | `incus`        |              Yes               |        Yes         |     No      | Without prices |   Yes    |

## [02]-[USE]

```toml
[dependencies]
zirbana-accounts = { version = "0.0.0", features = ["digitalocean"] }
zirbana-compute = { version = "0.0.0", features = ["digitalocean"] }
```

```rust
use zirbana_accounts::ProviderError;
use zirbana_accounts::digitalocean::Client;
use zirbana_compute::machines::digitalocean::{self, Region};
use zirbana_compute::machines::{Machine, Machines};

pub async fn droplet(token: &str, id: &str) -> Result<Option<Machine>, ProviderError> {
    let region = Region { client: Client::connect(token)?, slug: Some("fra1".to_owned()) };
    let droplets = Machines::from(digitalocean::Machines { region, size: "s-1vcpu-1gb".to_owned(), launch: None });
    droplets.read(id).await
}
```

## [03]-[OPERATIONS]

- `create` takes an owner UUID, and the provider's `launch` states what to create
- Store the owner UUID before dispatch. Pass the receipt to `recover`. Leave an uncertain purchase pending until its outcome is known
- `Receipt` holds what the provider answered. Pass it to `created` until the machine is ready
- `Receipt::awaiting` names a step a person takes first, after which `resume` continues
- AWS and Google Cloud use the owner UUID for idempotency. Retain the native location and `Machines::creation_account` across retries
- `Submission` holds the resource ID and the operation `status` follows
- `ProviderError::rejected` tells a refused change from one that may have taken effect
- Changes and deletions compare the recorded identity, owner and attachments with the provider before they send a request
- `delete` takes a stopped machine. Choose `DiskDisposition` for boot and data disks separately. Each must match a supported disk setting
- `Machines::offer` returns what the provider reports. `warnings` and `price_warnings` list each fact it could not read

## [04]-[SCOPES]

`Disks`, `Images` and `Addresses` take one scope of `machines`: `aws::Region`, `azure::ResourceGroup`, `digitalocean::Region`, `google::Zone` or `incus::Project`.

- `azure::Machines` reads and changes machines in any resource group, and creates them in the one its group names
- Provide an Azure interface ID or a subnet in `CreateRequest::network`. For address assignment use the full IP configuration ID and matching family
- Interfaces created with an Azure machine are deleted with it
- DigitalOcean recovery needs the returned IP. Detached IPv6 reservations have timestamps. IPv4 lacks an allocation ID and needs separate release
- Compute Engine identifies owned addresses by their native names. An existing address can be used by ID without taking ownership
- Azure captures images from generalized machines. Deregistering an EC2 image keeps its snapshots until explicitly removed
- Incus supports block and filesystem volumes and publishing snapshot images. Restore to the original stopped machine. Deletion removes its root disk
- Compute Engine prices cover machine types billed by vCPU, memory and accelerator at a rate the catalog names
