# Machines and storage of cloud providers

`zirbana-compute` creates, reads, changes and deletes machines, disks, snapshots, images and reserved addresses, and reads offers with prices, quotas and reservations. One set of operations covers every provider, and each value reports its owner so a program changes only what it created or adopted.

## Providers

Each provider is a feature, and none is on by default.

| Feature | Machines | Disks and images | Addresses | Offers | Quotas |
| :--- | :-: | :-: | :-: | :-: | :-: |
| `aws` | Yes | Yes | Yes | Yes | Yes |
| `azure` | Yes | Yes | Yes | Yes | Yes |
| `digitalocean` | Yes | Yes | Yes, never released | Yes | Yes |
| `google` | Yes | Yes | Yes | Without prices | Yes |
| `hostinger` | Order, power, rebuild, upgrade | No | No | Yes | No |
| `incus` | Yes | Yes | No | Without prices | Yes |

## Use

```toml
[dependencies]
zirbana-accounts = { version = "0.0.0", features = ["digitalocean"] }
zirbana-compute = { version = "0.0.0", features = ["digitalocean"] }
```

```rust
use zirbana_accounts::ProviderError;
use zirbana_accounts::digitalocean::Client;
use zirbana_compute::machines::{Machine, Machines, digitalocean};

pub async fn droplet(token: &str, id: &str) -> Result<Option<Machine>, ProviderError> {
    let droplets = digitalocean::Machines::new(Client::connect(token)?, Some("fra1".to_owned()), "s-1vcpu-1gb".to_owned());
    Machines::Digitalocean(droplets).read(id).await
}
```

## Operations

- `create` takes an owner UUID. Keep it before the call: after a lost reply, `recover` finds the machine by it, and AWS and Google Cloud also use it as the idempotency token
- `Submitted` holds the resource ID and the operation to follow with `status`. `ProviderError::rejected` tells a refused change from one that may have taken effect
- `delete` compares the recorded identity, owner and attachments with the provider before it sends a request
- `offers::read` returns what the provider reports, and lists in `warnings` each fact it could not read
