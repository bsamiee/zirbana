# [MESH_NETWORKS]

`zirbana-mesh-networks` manages WireGuard mesh networks through their control planes. It finds and removes peers, issues single-use enrollment keys and enables the routes a peer advertises.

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

use uuid::Uuid;
use zirbana_accounts::ProviderError;
use zirbana_mesh_networks::peers::{EnrollmentKeySpec, IssuedKey, Peers};
use zirbana_mesh_networks::tailscale::{Client, Credential};

pub async fn enroll(token: &str, request: Uuid) -> Result<IssuedKey, ProviderError> {
    let peers = Client::connect(Credential::AccessToken(token))?.tailnet("example.com");
    let groups = BTreeSet::from(["tag:server".to_owned()]);
    let spec = EnrollmentKeySpec { request, description: "web-1", groups: &groups, lifetime: Duration::from_mins(10), ephemeral: false };
    peers.create_enrollment_key(&spec).await
}
```

Store `request` before the call. On the machine, pass `IssuedKey::secret` to `tailscale up --auth-key` or `netbird up --setup-key`. Then find the peer with `discover` by the mesh address the machine reports, store its identity and call `delete_enrollment_keys(request)`.

## [02]-[ENROLLMENT]

- When the answer to `create_enrollment_key` is lost, call it again with the same request. It deletes the key nobody received and issues another
- To give up, call `delete_enrollment_keys`. It returns the keys it deleted. Call it on the network that issued them, as another network holds none
- Names join the description and the request ID. Tailscale allows 50 characters for both, so a description has at most 17
- Tailscale takes tags as groups (`tag:server`), and NetBird takes group IDs. A key issued through an OAuth client needs a tag that client owns
- NetBird documents a lifetime from one day to one year
- `enrollment_keys` lists every key of the network with its expiry. NetBird also lists used, expired and revoked keys, which are not `usable`

## [03]-[PEERS]

- `Peers` is a `Supplier<Peer>` of [`zirbana-accounts`](../../cloud/accounts/README.md): `discover`, `read`, `change` and `remove`
- Control planes record no owner, so `remove` takes the identity you recorded
- `Observation::ready` is false while a peer is disconnected, waits for approval or has a tailnet lock error
- `Observation::failure` holds the reason a control plane gives for keeping a peer out
- `Peer::expires` is the time a Tailscale device must sign in again, and is `None` when its key never expires. NetBird states no time
- `change` takes the Tailscale routes you manage, each with `true` to enable it or `false` to disable it. Every other enabled route stays
- Tailscale replaces the whole list without a version check, so the later of simultaneous writers wins. Call `change` again to restore your routes
- `Peer::routes` is `None` at NetBird, which keeps routes apart from peers

## [04]-[CONTROL_PLANES]

- Hold any control plane as `Arc<dyn Peers>`
- To add another, implement `Supplier<Peer>` and list, issue and revoke keys through `Peers`
- `tailscale::Client` takes an access token or an OAuth client
- OAuth clients need the scopes `devices:core`, `devices:routes` and `auth_keys` for these operations
- `netbird::Client` takes a token and the URL of the management API with its path (`https://api.netbird.io/api`)
- Without that path the server answers 404, so `read` finds no peer and `remove` counts it as gone
