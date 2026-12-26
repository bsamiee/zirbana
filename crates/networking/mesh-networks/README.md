# [MESH_NETWORKS]

`zirbana-mesh-networks` adds machines to a WireGuard mesh of Tailscale or NetBird and removes them. It issues enrollment keys that work once, finds and deletes peers, and enables or withdraws the address ranges a peer routes.

You install and start the client of the mesh on each machine yourself. The library neither reads nor writes access rules, so write rules for the tag or group before a machine joins.

## [01]-[ADD_A_MACHINE]

```toml
[dependencies]
futures = "0.3"
uuid = "1"
zirbana-accounts = { git = "https://github.com/bsamiee/zirbana", rev = "<revision>" }
zirbana-mesh-networks = { git = "https://github.com/bsamiee/zirbana", rev = "<revision>", features = ["tailscale"] }
```

Features are `tailscale`, and `netbird` for the hosted service or your own server. Neither is on by default. The package needs the nightly Rust of [`rust-toolchain.toml`](../../../rust-toolchain.toml).

This function lets one machine join and returns what you need to remove it later. Your `join` runs `tailscale up --auth-key` or `netbird up --setup-key` on the machine with `IssuedKey::secret`, and returns the mesh address the machine then has.

```rust
use core::error::Error;
use core::future::ready;
use core::net::IpAddr;
use core::time::Duration;
use std::collections::BTreeSet;

use futures::TryStreamExt;
use uuid::Uuid;
use zirbana_accounts::{Recorded, Supplier};
use zirbana_mesh_networks::peers::{EnrollmentKeySpec, IssuedKey, Peer, Peers};
use zirbana_mesh_networks::tailscale::{Client, Credential};

pub async fn enroll(token: &str, request: Uuid, join: impl AsyncFnOnce(IssuedKey) -> Result<IpAddr, Box<dyn Error>>) -> Result<Option<Recorded>, Box<dyn Error>> {
    let tailnet = Client::connect(Credential::AccessToken(token))?.tailnet("example.com");
    let groups = BTreeSet::from(["tag:server".to_owned()]);
    let spec = EnrollmentKeySpec { request, description: "web-1", groups: &groups, lifetime: Duration::from_mins(10), ephemeral: false };
    let address = join(tailnet.create_enrollment_key(&spec).await?).await?;
    let peers: &dyn Supplier<Peer> = &tailnet;
    let found = peers.discover().try_filter(|peer| ready(peer.observed.addresses.contains(&address))).try_next().await?;
    tailnet.delete_enrollment_keys(request).await?;
    Ok(match found {
        Some(peer) => Some(peers.record(&peer, Some(request)).await?),
        None => None,
    })
}
```

Store `request` before the call, with a new one for each machine, and the returned `Recorded` after it. If the program stopped after the machine joined, find the machine by its address with `discover`. Otherwise call the function again.

## [02]-[ENROLLMENT_KEYS]

Whoever holds an unused key can join the mesh with its groups. Keep `lifetime` short, and call `delete_enrollment_keys(request)` when the machine joined or when you give up. Call it on the network that issued the key, as any other finds none and reports no error.

- `lifetime` limits the use of the key. A machine that joined stays in the mesh
- `create_enrollment_key` deletes the earlier key of the same `request`. Do not call it again while a machine still joins
- With `ephemeral`, the control plane deletes the peer once it was offline for a while

| [INDEX] | [SUBJECT]                 | [TAILSCALE]                | [NETBIRD]                |
| :-----: | :------------------------ | :------------------------- | :----------------------- |
|  [01]   | `groups`                  | Tags, such as `tag:server` | Group IDs                |
|  [02]   | `lifetime`                | Up to 90 days              | One day to one year      |
|  [03]   | `description`             | At most 17 characters      | No limit in this library |
|  [04]   | Approval of a new machine | Given by the key           | Decided by the account   |

At Tailscale, state a tag. Without one, the machine belongs to the user of the token and drops out of the mesh when its own key expires, which `Peer::expires` states.

## [03]-[PEERS]

`discover`, `read`, `change` and `remove` are operations of [`zirbana-accounts`](../../cloud/accounts/README.md).

Peers are ready for private paths when the control plane reports a connection, an address and approval without failures. Expired NetBird logins, expired Tailscale device keys, tailnet lock errors and blocked incoming connections rule out those paths. Discovery includes these peers and external Tailscale devices. Private paths exclude external devices because shared machines can lack outbound access. [Tailscale sharing](https://tailscale.com/docs/features/sharing)

`remove` ends the connections of a machine in the mesh, and it needs a new key to come back. Control planes record no owner, so `remove` deletes any peer you name, also one that somebody else added. If you reach the machine through the mesh alone, you lose access to it.

## [04]-[ROUTES]

`Peer::routes` holds the address ranges a peer offers (`advertised`) and those in use (`enabled`). `change` takes ranges, each with `true` to enable it or `false` to withdraw it. Other enabled ranges stay.

- At Tailscale, a range carries traffic once the machine advertises it too, for example with `tailscale set --advertise-routes`
- At NetBird, a peer routes the resources of each network it is a router of, and its older routes. Domains among them are left out
- `change` switches a NetBird resource or route that this peer alone serves
- For other ranges, `change` adds a resource to the network named for the peer ID with description `Routes for peer <id>`
- Networks with the same name and another description block creation
- NetBird changes enable new ranges before withdrawing old ones. A partial change can leave both enabled. Repeat the change to finish
- Added resources are in no group, so nobody reaches them until your policies admit them
- `change` refuses to withdraw a NetBird range that other peers route too
- `remove` deletes the marked network before the peer. Move other routers, policies and unrelated resources out first
- Remove the peer as a router from any other network before deleting it

`Peer::routes` is `None` for external Tailscale devices, when a NetBird token cannot read networks and routes, or when the server is too old to have networks. `change` is refused then.

If programs change the routes of one machine at the same moment, the later one can undo the other. Call `change` again.

## [05]-[CREDENTIALS]

`tailscale::Client` takes an access token, or an OAuth client with the scopes `devices:core`, `devices:routes` and `auth_keys`. Keys of an OAuth client need at least one tag which that client owns.

`netbird::Client` takes a token and the URL of the management API with its path, such as `https://api.netbird.io/api`. The token needs write access to networks and routes for `change`.
