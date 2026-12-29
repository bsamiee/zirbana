# [MESH_NETWORKS]

`zirbana-mesh-networks` adds machines to a WireGuard mesh of Tailscale or NetBird and removes them. It issues enrollment keys that work once, finds, approves and deletes peers, and enables or withdraws the address ranges a peer routes.

You install and start the client of the mesh on each machine yourself. The library neither reads nor writes access rules, so write rules for the tag or group before a machine joins.

## [01]-[ADD_A_MACHINE]

```toml
[dependencies]
uuid = "1"
zirbana-accounts = { git = "https://github.com/bsamiee/zirbana", rev = "<revision>" }
zirbana-mesh-networks = { git = "https://github.com/bsamiee/zirbana", rev = "<revision>", features = ["tailscale"] }
```

Features are `tailscale`, and `netbird` for the hosted service or your own server. Neither is on by default. The package needs the nightly Rust of [`rust-toolchain.toml`](../../../rust-toolchain.toml).

This function lets one machine join and returns what you need to remove it later. Your `join` runs `tailscale up --auth-key` or `netbird up --setup-key` on the machine with `IssuedKey::secret`, and returns the mesh address the machine then has.

```rust
use core::error::Error;
use core::net::IpAddr;
use core::time::Duration;
use std::collections::BTreeSet;

use uuid::Uuid;
use zirbana_accounts::{ObjectReference, Supplier};
use zirbana_mesh_networks::peers::{EnrollmentKeySpec, IssuedKey, Peer, Peers};
use zirbana_mesh_networks::tailscale::{Client, Credential};

pub async fn enroll(token: &str, request: Uuid, join: impl AsyncFnOnce(IssuedKey) -> Result<IpAddr, Box<dyn Error>>) -> Result<ObjectReference, Box<dyn Error>> {
    let tailnet = Client::connect(Credential::AccessToken(token))?.tailnet("example.com");
    let groups = BTreeSet::from(["tag:server".to_owned()]);
    let spec = EnrollmentKeySpec { request, description: "web-1", groups: &groups, lifetime: Duration::from_mins(10), ephemeral: false };
    let peers: &dyn Peers = &tailnet;
    let address = join(peers.create_enrollment_key(&spec).await?).await;
    let cleanup = peers.delete_enrollment_keys(request).await;
    let address = address?;
    cleanup?;
    let peer = peers.peer_at(address, Duration::from_mins(1)).await?;
    let supplier: &dyn Supplier<Peer> = peers;
    Ok(supplier.record(&peer, Some(request)).await?)
}
```

Store `request` before the call, with a new one for each machine, and the returned `ObjectReference` after it. If the program stopped after the machine joined, revoke any remaining key and find the machine by its address with `peer_at`. Otherwise call the function again.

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

`create_enrollment_key` checks the lifetime and Tailscale description before revoking any earlier keys. Use ASCII letters, digits, spaces and hyphens for Tailscale. The request ID and its separator take 33 of the 50 characters.

At Tailscale, state a tag. Without one, the machine belongs to the user of the token and drops out of the mesh when its own key expires, which `Peer::expires` states.

## [03]-[PEERS]

`discover`, `read`, `change` and `remove` are operations of [`zirbana-accounts`](../../cloud/accounts/README.md).

On `&dyn Peers`, `peer_at` waits for one peer to report the address. It refuses duplicate matches and returns a peer awaiting approval too. On `&dyn Supplier<Peer>`, use `settle(&reference, &Change::Approval(true), request, within)` to grant approval or `Change::Approval(false)` to revoke it. NetBird requires a plan with peer approval.

`settle` submits the change and waits for the control plane to report it within one deadline. If a reply is lost, it reads the peer again. After an interruption, repeat the same change against the recorded peer. A timeout can leave the change in effect. Read the returned observation's `ready` field before using a private path.

Peers are ready for private paths when the control plane reports a connection, an address and approval without failures. Expired NetBird logins, expired Tailscale device keys, tailnet lock errors and blocked incoming connections rule out those paths. Discovery includes these peers and external Tailscale devices. Private paths exclude external devices because shared machines can lack outbound access. [Tailscale sharing](https://tailscale.com/docs/features/sharing)

`remove` ends the connections of a machine in the mesh, and it needs a new key to come back. Control planes record no owner, so `remove` deletes any peer you name, also one that somebody else added. If you reach the machine through the mesh alone, you lose access to it.

## [04]-[ROUTES]

`Peer::routes` holds the address ranges a peer offers (`advertised`) and those in use (`enabled`). `Change::Routes` takes a map of prefixes to `true` to enable or `false` to withdraw. Host bits are ignored. Conflicting changes for one prefix fail before writing. Other enabled ranges stay. Use `settle` to wait for the control plane to report the new selection.

- At Tailscale, a range carries traffic once the machine advertises it too, for example with `tailscale set --advertise-routes`
- At NetBird, a peer routes the resources of each network it is a router of, and its older routes. Domains among them are left out
- `change` switches a NetBird resource or route that this peer alone serves
- For other ranges, `change` adds a resource to the network named for the peer ID with description `Routes for peer <id>`
- Networks with the same name and another description block creation
- NetBird changes enable new ranges before withdrawing old ones. A partial change can leave both enabled. Repeat the change to finish
- Added resources are in no group, so nobody reaches them until your policies admit them
- `change` refuses to withdraw a NetBird range that other peers route too
- `remove` deletes every marked network of the peer before deleting the peer. Move other routers, policies and unrelated resources out first
- Remove the peer as a router from any other network before deleting it

`Peer::routes` is `None` for external Tailscale devices, when a NetBird token cannot read networks and routes, or when the server is too old to have networks. Route changes are refused then.

If programs change the routes of one machine at the same moment, the later one can undo the other. Call `change` again.

## [05]-[CREDENTIALS]

`tailscale::Client` takes an access token, or an OAuth client with the scopes `devices:core`, `devices:routes` and `auth_keys`. Keys of an OAuth client need at least one tag which that client owns.

`netbird::Client` takes a token and the URL of the management API with its path, such as `https://api.netbird.io/api`. The token needs write access to networks and routes for `change`.
