# Mesh networks

`zirbana-mesh-networks` manages WireGuard mesh networks through their control planes. It lists and removes peers, issues single-use enrollment keys and reads and enables the routes a peer advertises.

Each control plane is a feature: `tailscale` and `netbird`, hosted or self-managed. No feature is on by default.

## Use

```toml
[dependencies]
zirbana-accounts = "0.0.0"
zirbana-mesh-networks = { version = "0.0.0", features = ["tailscale"] }
```

```rust
use std::collections::BTreeSet;
use core::time::Duration;

use zirbana_accounts::ProviderError;
use zirbana_mesh_networks::enrollment_keys::{EnrollmentKey, EnrollmentKeySpec};
use zirbana_mesh_networks::tailscale::{Client, Credential};

pub async fn enroll(token: &str) -> Result<EnrollmentKey, ProviderError> {
    let tailnet = Client::connect(Credential::AccessToken(token))?.tailnet("example.com");
    let spec = EnrollmentKeySpec { description: "web-1", lifetime: Duration::from_mins(10), ephemeral: false };
    tailnet.create_auth_key(&spec, &BTreeSet::from(["server".to_owned()]), true).await
}
```

- `peers::Peers` lists and deletes peers on either control plane
- `tailscale::Client` takes an access token or an OAuth client, and renews the OAuth grant before it expires
- `netbird::Client` takes the management API's URL and a token, and issues setup keys that join groups
