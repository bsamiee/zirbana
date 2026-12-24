# [MESH_NETWORKS]

`zirbana-mesh-networks` manages WireGuard mesh networks through their control planes. It finds and removes peers, issues single-use enrollment keys and reads and enables the routes a peer advertises.

Each control plane is a feature: `tailscale`, and `netbird` hosted or self-managed. No feature is on by default.

## [01]-[USE]

```toml
[dependencies]
zirbana-accounts = "0.0.0"
zirbana-mesh-networks = { version = "0.0.0", features = ["tailscale"] }
```

```rust
use core::time::Duration;
use std::collections::BTreeSet;

use zirbana_accounts::ProviderError;
use zirbana_mesh_networks::peers::{EnrollmentKey, EnrollmentKeySpec, Peers};
use zirbana_mesh_networks::tailscale::{Client, Credential};

pub async fn enroll(token: &str) -> Result<EnrollmentKey, ProviderError> {
    let peers = Client::connect(Credential::AccessToken(token))?.tailnet("example.com");
    let spec = EnrollmentKeySpec { description: "web-1", groups: &BTreeSet::from(["server".to_owned()]), lifetime: Duration::from_mins(10), ephemeral: false };
    peers.create_enrollment_key(&spec).await
}
```

- `Peers` is a `Supplier<Peer>` of [`zirbana-accounts`](../../cloud/accounts/README.md): `discover`, `read`, `change` and `remove`
- `change` sets the routes of a peer that Tailscale enables. `Peer::routes` holds the advertised and the enabled ones, and is `None` at NetBird
- Control planes record no owner, so `remove` takes the identity you recorded
- Hold any control plane as `Arc<dyn Peers>`, and implement `Peers` to add another
- Enrollment keys enroll one peer each into their groups: tags at Tailscale, group IDs at NetBird
- Enrollment keys name their network, and another network refuses them. NetBird needs a lifetime from one day to one year
- `tailscale::Client` takes an access token or an OAuth client, and renews the OAuth grant before it expires
- `netbird::Client` takes the URL of the management API and a token
