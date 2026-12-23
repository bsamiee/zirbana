# Machines and storage of cloud providers

`zirbana-compute` creates, reads, changes and deletes machines, disks, snapshots, images and reserved addresses, and reads offers with prices, quotas and reservations. One set of operations covers every provider, and each value reports its owner so a program changes only what it created or adopted.

## [01]-[PROVIDERS]

Each provider is a feature, and none is on by default. `Machines`, `Disks`, `Images` and `Addresses` each hold any implementation of their provider trait.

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
- Store the owner UUID before the call. `recover` finds the machine by it after a lost reply
- `Receipt` holds what the provider answered. Pass it to `created` until the machine is ready
- `Receipt::awaiting` names a step a person takes first, after which `resume` continues
- AWS and Google Cloud also use the owner UUID as their idempotency token
- `Submission` holds the resource ID and the operation `status` follows
- `ProviderError::rejected` tells a refused change from one that may have taken effect
- Changes and deletions compare the recorded identity, owner and attachments with the provider before they send a request
- `delete` takes a stopped machine whose disks are already kept or deleted as requested. `update` stops it and sets both
- `Machines::offer` returns what the provider reports. `warnings` and `price_warnings` list each fact it could not read

## [04]-[SCOPES]

`Disks`, `Images` and `Addresses` take one scope of `machines`: `aws::Region`, `azure::ResourceGroup`, `digitalocean::Region`, `google::Zone` or `incus::Project`.

- `azure::Machines` reads and changes machines in any resource group, and creates them in the one its group names
- Azure machines take the ID of a network interface, or create one in the subnet of `CreateRequest::network`
- Interfaces created with an Azure machine are deleted with it
- DigitalOcean marks a reserved IPv4 address by a tag on the Droplet it was created for. Any other is owned by its recorded ID
- Compute Engine takes no label on a new address, so the address's name holds its owner
- Azure images are captured from a virtual machine generalized beforehand. Deleting an EC2 image deletes its snapshots
- Compute Engine prices cover machine types billed by vCPU, memory and accelerator at a rate the catalog names
