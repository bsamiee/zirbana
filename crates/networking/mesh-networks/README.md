# [MESH_NETWORKS]

`zirbana-mesh-networks` adds machines to a WireGuard mesh and removes them, through the API of its control plane. It issues enrollment keys that work once, finds and deletes peers, and at Tailscale enables the routes a peer offers.

Control planes are features: `tailscale`, and `netbird` for the hosted service or your own server. No feature is on by default. The library needs a nightly Rust toolchain. On the machines, you install and start the client of the mesh yourself.

## [01]-[USE]

```toml
[dependencies]
futures = "0.3"
uuid = "1"
zirbana-accounts = "0.0.0"
zirbana-mesh-networks = { version = "0.0.0", features = ["tailscale"] }
```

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
    Ok(found.map(|peer| Recorded { identity: peer.identity, owner: Some(request) }))
}
```

Store `request` before the call and the returned `Recorded` after it. The library cannot tell which key a peer used, so you find the peer by its mesh address.

## [02]-[ENROLLMENT_KEYS]

One key admits one machine. `lifetime` ends the time in which the key can be used, and a machine that joined stays in the mesh afterwards. With `ephemeral`, the control plane deletes the peer by itself once it was offline for a while.

Whoever holds an unused key can join with its groups. Keep the lifetime short, and call `delete_enrollment_keys(request)` when a machine joined or when you give up. It deletes every key of that request and returns them. Machines that joined with one stay.

`create_enrollment_key` first deletes the keys of the same request and then issues a new one. A second call therefore ends the key of the first. Use one request for each machine, and do not call again while a machine still joins.

| [INDEX] | [SUBJECT]                 | [TAILSCALE]                                    | [NETBIRD]                  |
| :-----: | :------------------------ | :--------------------------------------------- | :------------------------- |
|  [01]   | `groups`                  | Tags, such as `tag:server`                     | Group IDs                  |
|  [02]   | `lifetime`                | Up to 90 days                                  | One day to one year        |
|  [03]   | `description`             | At most 17 characters                          | No limit in this library   |
|  [04]   | Approval of a new machine | By the key itself                              | By settings of the account |
|  [05]   | `Peer::expires`           | Time to sign in again, `None` if there is none | Always `None`              |
|  [06]   | `Peer::routes`            | Advertised and enabled ones                    | Always `None`              |

Tailscale's key approves the machine even where the tailnet asks an administrator to approve devices. Without a tag, a device belongs to the user of the token and has to sign in again when its own key expires.

## [03]-[PEERS]

`Peers` extends `Supplier<Peer>` of [`zirbana-accounts`](../../cloud/accounts/README.md), which gives you `discover`, `read`, `change` and `remove`.

Peers are `ready` when they are approved and connected, and Tailscale reports no tailnet lock error. `Observation::failure` holds the reason a control plane gives for keeping a peer out.

`remove` deletes the peer from the control plane, which ends its connections in the mesh. The client on the machine stays installed, and needs a new key to come back. An unused key stays valid, so delete that too. Control planes record no owner, so `remove` deletes any peer you name, also one that somebody else added.

## [04]-[ROUTES_AND_ACCESS]

At Tailscale, `change` takes the ranges you manage, each with `true` to enable it or `false` to disable it. All other enabled routes stay. A route carries traffic once the machine advertises it as well, for example with `tailscale set --advertise-routes`. The library reads that list and cannot change it. The order of both does not matter.

Tailscale replaces the whole list of a device at once and offers no version to compare. When programs write at the same time, the later one can undo the other. Call `change` again, which writes only when your routes differ.

NetBird keeps routes apart from peers. The library does not read them, and refuses `change` there as unsupported.

Access rules decide who reaches whom. The library neither reads nor writes them at either control plane, and it changes no tags or groups of a peer. Write rules that admit the tag or group before a machine joins.

## [05]-[INTERRUPTIONS]

Every call can be repeated after a lost reply or a stopped program:
- `create_enrollment_key` with the same request deletes the key nobody received and issues another
- `delete_enrollment_keys` deletes what is left. Call it on the network that issued the keys, as another one finds none and reports no error
- `remove` succeeds when the peer is gone
- `change` reads the routes again and writes the difference

If your program stopped after the machine joined, look for its address with `discover` before you issue another key.

## [06]-[CREDENTIALS]

`tailscale::Client` takes an access token or an OAuth client with the scopes `devices:core`, `devices:routes` and `auth_keys`. Tokens of an OAuth client are renewed by the library. Its keys need at least one tag which that client owns.

`netbird::Client` takes a token and the URL of the management API with its path, such as `https://api.netbird.io/api`.
