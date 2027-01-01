# [PROVIDERS]

Environments can order servers from one account, manage DNS in another and keep backups with a third supplier. Apps keep their resource requests when these choices change.

## [01]-[ACCOUNTS]

`secrets.suppliers` selects where `zirbana` reads supplier credentials and machine SSH keys. Environments inherit the backend's source, which defaults to process environment variables. `secrets.state` selects credentials for the [state store](definition.md#05-stores) separately. A remote or sealed [source](security.md#011-sources) supplies a whole set of credentials. The caller supplies the login to that source.

Use `credential` to select a second login for a machine, network, zone, store or service. This machine uses a Droplet already running in the client's account.

```ts
import { machine } from 'zirbana';
import { digitalocean } from 'zirbana/digitalocean';

const size = digitalocean.droplet({ region: 'fra1', size: 's-1vcpu-1gb', credential: 'CLIENT_A' });
export const web = machine('web', size, { existing: '481516234', connection: { user: 'deploy' } });
```

`CLIENT_A` prefixes every required and optional variable in the supplier's rows below. The first complete row wins, so this login takes `CLIENT_A_DIGITALOCEAN_TOKEN` or `CLIENT_A_DIGITALOCEAN_ACCESS_TOKEN`. If both are missing, the plan names the missing login. An unprefixed token or a login on the computer cannot fill a gap in a named account.

Replace supplier credentials at their source under the same prefix. Changing the prefix of an ordered machine changes its declared scope and requires a replacement. [SSH key rotation](machines.md#012-shared_hosts) changes the machine login separately.

Attached disks and addresses share the machine's account. A [detached asset](machines.md#052-attachments) can select another login. A snapshot of a declared disk inherits that disk's account.

### [01.1]-[CREDENTIALS]

| [INDEX] | [SUPPLIER]    | [VARIABLES]                                                        | [OPTIONAL]             |
| :-----: | :------------ | :----------------------------------------------------------------- | :--------------------- |
|  [01]   | AWS           | `AWS_ACCESS_KEY_ID`, `AWS_SECRET_ACCESS_KEY`                       | `AWS_SESSION_TOKEN`    |
|  [02]   | AWS           | `AWS_ROLE_ARN`, `AWS_WEB_IDENTITY_TOKEN_FILE`                      |                        |
|  [03]   | Azure         | `AZURE_ACCESS_TOKEN`                                               | `AZURE_AUTHORITY_HOST` |
|  [04]   | Azure         | `AZURE_TENANT_ID`, `AZURE_CLIENT_ID`, `AZURE_CLIENT_SECRET`        | `AZURE_AUTHORITY_HOST` |
|  [05]   | Azure         | `AZURE_TENANT_ID`, `AZURE_CLIENT_ID`, `AZURE_FEDERATED_TOKEN_FILE` | `AZURE_AUTHORITY_HOST` |
|  [06]   | Azure         | `AZURE_GITHUB_TENANT_ID`, `AZURE_GITHUB_CLIENT_ID`                 | `AZURE_AUTHORITY_HOST` |
|  [07]   | Azure         | `AZURE_CLIENT_ID`                                                  | `AZURE_AUTHORITY_HOST` |
|  [08]   | Google Cloud  | `GOOGLE_SERVICE_ACCOUNT_JSON`                                      |                        |
|  [09]   | Google Cloud  | `GOOGLE_EXTERNAL_ACCOUNT_JSON`                                     |                        |
|  [10]   | DigitalOcean  | `DIGITALOCEAN_TOKEN`                                               |                        |
|  [11]   | DigitalOcean  | `DIGITALOCEAN_ACCESS_TOKEN`                                        |                        |
|  [12]   | Spaces        | `SPACES_KEY`, `SPACES_SECRET`                                      |                        |
|  [13]   | Hostinger     | `HOSTINGER_API_TOKEN`                                              |                        |
|  [14]   | Incus         | `INCUS_CLIENT_IDENTITY`                                            | `INCUS_SERVER_CA`      |
|  [15]   | Cloudflare    | `CLOUDFLARE_API_TOKEN`                                             |                        |
|  [16]   | Cloudflare R2 | `R2_ACCESS_KEY_ID`, `R2_SECRET_ACCESS_KEY`, `R2_ENDPOINT`          | `R2_SESSION_TOKEN`     |
|  [17]   | Backblaze B2  | `B2_APPLICATION_KEY_ID`, `B2_APPLICATION_KEY`                      |                        |
|  [18]   | S3-compatible | `S3_ACCESS_KEY_ID`, `S3_SECRET_ACCESS_KEY`                         | `S3_SESSION_TOKEN`     |
|  [19]   | Tailscale     | `TAILSCALE_API_KEY`                                                |                        |
|  [20]   | Tailscale     | `TAILSCALE_OAUTH_CLIENT_ID`, `TAILSCALE_OAUTH_CLIENT_SECRET`       |                        |
|  [21]   | NetBird       | `NETBIRD_TOKEN`                                                    |                        |
|  [22]   | PostgreSQL    | `PGPASSWORD`                                                       |                        |
|  [23]   | Neon          | `NEON_API_KEY`                                                     |                        |

- `GOOGLE_*_JSON` and both Incus variables hold the text itself. `INCUS_CLIENT_IDENTITY` is a certificate with its key, in PEM
- Incus over a Unix socket uses access to that socket
- `R2_ENDPOINT` is `https://<account>.r2.cloudflarestorage.com`
- `hosted` with R2 uses the unprefixed R2 variables and `CLOUDFLARE_API_TOKEN` to read bucket access through Cloudflare's API
- For PostgreSQL state, `credential: 'OPS'` selects `OPS_PGPASSWORD`. The state identity stays `ZIRBANA_ROOT_KEY`
- `AZURE_GITHUB_*` uses GitHub Actions OIDC with audience `api://AzureADTokenExchange` unless `AZURE_OIDC_AUDIENCE` overrides it
- `AZURE_CLIENT_ID` selects a user-assigned identity only when no other required Azure variable is set
- Set `AZURE_AUTHORITY_HOST` for Azure Government or Azure China. Each login defaults to Azure Public within its own source and prefix

With the environment as source, an unprefixed supplier can use the computer's login when none of its required variables is set.

| [INDEX] | [SUPPLIER]   | [LOGIN]                                                         | [SIGN_IN]                               |
| :-----: | :----------- | :-------------------------------------------------------------- | :-------------------------------------- |
|  [01]   | AWS          | Default chain of the SDK, such as a profile or an instance role | `aws login` or `aws sso login`          |
|  [02]   | Azure        | Developer tools, or managed identity with `IDENTITY_ENDPOINT`   | `az login`                              |
|  [03]   | Google Cloud | Application Default Credentials                                 | `gcloud auth application-default login` |

Errors name the command when the computer has no login or its login ended. When a supplier's variables are incomplete, or an external source lacks them, the error lists every row that would complete the login, under its prefix.

Machines, networks, zones and services with the same prefix share one client of their supplier. The client keeps an Azure token until five minutes before it expires, so `az` starts once per Azure service. State and backup stores at AWS, Azure and Google Cloud obtain a first credential before they open, so a refused login names the store and its variables.

Set `AZURE_TOKEN_CREDENTIALS` to `prod` or `ManagedIdentityCredential` to select managed identity even without `IDENTITY_ENDPOINT`.

[Compute](../../crates/cloud/compute/README.md#02-providers) lists the rights needed for orders and quota reads.

Azure, Google Cloud and Neon refuse a change while another one of the same object runs. The engine sends it again once the object is free, for up to four minutes. When somebody else changed an object after the engine read it, Azure, Google Cloud and Incus refuse the change too. The engine then reads the object again and starts from its newer state.

## [02]-[SUPPORT]

Definitions select a supplier for each operation.

| [INDEX] | [SUPPLIER]   | [MACHINES] | [DISKS] | [ADDRESSES] | [NETWORKS] | [DNS] | [STATE_AND_BACKUPS] | [HOSTED]   |
| :-----: | :----------- | :--------: | :-----: | :---------: | :--------: | :---: | :------------------ | :--------- |
|  [01]   | AWS          |    Yes     |   Yes   |     Yes     |    Yes     |  Yes  | S3                  | PostgreSQL |
|  [02]   | Azure        |    Yes     |   Yes   |     Yes     |    Yes     |  Yes  | Blob Storage        | PostgreSQL |
|  [03]   | Google Cloud |    Yes     |   Yes   |     Yes     |    Yes     |  Yes  | Cloud Storage       | PostgreSQL |
|  [04]   | DigitalOcean |    Yes     |   Yes   |     Yes     |    Yes     |  Yes  | `s3Compatible`      | PostgreSQL |
|  [05]   | Hostinger    |    Yes     |   No    |     No      |     No     |  No   | No                  | No         |
|  [06]   | Incus        |    Yes     |   Yes   |     No      |     No     |  No   | No                  | No         |
|  [07]   | Cloudflare   |     No     |   No    |     No      |  Tunnels   |  Yes  | R2                  | No         |
|  [08]   | Neon         |     No     |   No    |     No      |     No     |  No   | No                  | PostgreSQL |

Other supported stores include S3-compatible endpoints and PostgreSQL for state, and Backblaze B2 for backups. Tailscale and hosted or self-managed NetBird supply mesh observations. `plan` reads hosted buckets at AWS, Cloudflare and DigitalOcean. The [object storage package](../../crates/storage/object-storage/README.md) manages them in Rust, and deployment withholds apps that require them. See [PostgreSQL](postgresql.md#06-hosted_servers) for hosted database guarantees.

Definitions choose from registered suppliers. In Rust, implement [`Scope` and `Supplier<T>`](../../crates/cloud/accounts/README.md#06-add_a_supplier) for an account, or derive supplier behavior from `Natives` and `Kind`. Each supplier defines native identity, comparisons and when it can repeat an order. It says once what each word of its API means for an object, which is ready, pending, on its way out or failed, and refuses an order it cannot take before it sends anything. IDs compare without regard to case at every supplier. A definition keeps subscriptions, resource groups, locations and storage accounts of Azure in lowercase, so that another spelling is the same place. One change moves an address from its recorded machine to the next. A disk or an address on a server that was made again under its recorded name counts as attached elsewhere, as the immutable identity of the server differs. One on a server that was only renamed stays where it was.

## [03]-[OWNERSHIP]

State relates a [declaration address](definition.md#02-identity) to the kind of object, its provider, native ID, immutable identity and known account, region and zone. `existing` records a reference. `adopt` also records an owning request and allows the engine to change the object on the same apply. Another owner or a replacement at the same native ID blocks a change.

Recorded lookups and retries require the same provider and access to the recorded account. Region and zone must agree wherever both sides supply them. This keeps a lookup in another location from counting as proof of deletion. For networks, `plan` also refuses a different account because a new order could duplicate the network there. Hostinger exposes no account ID. Switching tokens can make a running server appear absent while its subscription continues to renew.

Suppliers store the owning request as an `owning-request` tag or label where supported. Incus uses `user.owning-request`, DigitalOcean uses `owning-request:<id>`, and Cloud SQL uses a label qualified by a hash of the server name so a clone cannot claim its source's mark. Neon keeps it at the end of the name of a project or branch, as its annotations cannot change. Tailscale devices have it at the end of their host name, and NetBird peers are in a group with it in the name. Cloudflare DNS records use their comment and Azure DNS records their metadata. An object at Azure without such a tag belongs to the request in the name its order gave it, as does a disk, snapshot, image or address of Compute Engine without the label. Releasing a mark sets its UUID to zero. [`mark`](definition.md#032-lost_state) reclaims an object after state loss when its mark still proves the former request.

Objects carry no mark where their supplier has no writable tag, label, comment or metadata for them. That includes servers at Hostinger, tunnels, connection pools, buckets at R2 and Spaces, and the firewall rules of a network. A generated name or description can still identify some orders. Different projects can independently adopt the same unmarked object, so account for other users before deleting it. In Rust, `guarantees().ownership` of a supplier answers for each kind of object: `Writable`, `ReadOnly` or `Unrecorded`.

### [03.1]-[INVENTORY]

`zirbana inventory production` lists objects visible in the accounts and locations selected by the definition. It reads machines and supported disks, snapshots, images and addresses, networks and subnets, hosted database servers, managed DNS zones and records, hosted buckets, tunnels and mesh peers. A failed read leaves the other results visible. The command reports the unread scope and exits with an error.

`--undeclared` selects objects without a matching declaration. A reused native ID can appear here when the identity, provider, account or location conflicts with the record. The JSON report includes the survey time, matched `address`, observed identity, account, location and holder where known.

DNS records and mesh peers can share a declaration's name and still appear under `--undeclared`. In that case `related` names the possible connection.

DNS observations include the parent zone and native record, even for unsupported types. A public route must have published the same name and type in that zone. A marked record must carry the publication's owner. An unmarked record must match the TTL and proxy setting and contain only published values. A zone can appear even when its records are unreadable.

Mesh observations include the peer ID, addresses, groups and readiness. A peer belongs to the machine whose recorded [membership](networks.md#043-members_of_a_mesh) has its ID, whatever name either has.

Use the native ID in [`existing` or `adopt`](definition.md#03-existing_objects). On the first plan, compare the identity and holder in the account survey with the changes proposed for that address. A size difference on an adopted machine can stop the server during resize. To [mount a disk](machines.md#05-disks_and_addresses) from inventory, declare its current filesystem.

## [04]-[LOST_REPLIES]

Orders get a request UUID before dispatch. When a reply is lost, `apply` looks for the native ID if one came back, otherwise for evidence of the request, in the same run or in the next. It continues with the object it finds. It can repeat an unanswered order only while the supplier recognizes the request token or refuses a duplicate name. A change without an answer goes out again after a pause unless the object shows it, and an accepted one five minutes after its supplier took it. When a supplier refuses an order, `apply` looks once more before it ends the request, as the supplier's own client can have sent it twice. If that look fails, the next run looks again and waits for that time before it orders. In Rust, `guarantees()` of a supplier [answers both](../../crates/cloud/accounts/README.md#041-lost_replies) for each kind of object, and a kind that states nothing is never ordered twice. A deletion can stay without an answer while another object takes the name. The next `destroy` then counts its own object as gone and leaves the other one alone. Before a deletion was sent, it refuses an object that was replaced or has the mark of another owner.

| [INDEX] | [SUPPLIER]               | [OBJECT]                               | [FOUND_BY]   | [NOT_FOUND]                   |
| :-----: | :----------------------- | :------------------------------------- | :----------- | :---------------------------- |
|  [01]   | AWS                      | Server, disk                           | Tag          | Retry for 12 hours, then wait |
|  [02]   | AWS                      | Image, PostgreSQL server               | Tag          | Retry                         |
|  [03]   | AWS                      | Snapshot, address                      | Tag          | Wait                          |
|  [04]   | Azure, Google Cloud      | Server, disk, snapshot, image, address | Name         | Retry                         |
|  [05]   | Incus                    | Server, disk, snapshot                 | Name         | Retry                         |
|  [06]   | Incus                    | Image                                  | Mark         | Wait                          |
|  [07]   | DigitalOcean             | Disk, PostgreSQL server                | Name or tag  | Retry                         |
|  [08]   | DigitalOcean             | Server, snapshot, image                | Name or tag  | Wait                          |
|  [09]   | DigitalOcean             | Reserved address                       | No mark      | Wait                          |
|  [10]   | Hostinger                | Server                                 | Host name    | Wait                          |
|  [11]   | Cloudflare               | Tunnel                                 | Name         | Retry                         |
|  [12]   | All                      | Network, subnet, peering, NAT gateway  | Mark or name | Wait                          |
|  [13]   | Azure, Google Cloud      | PostgreSQL server                      | Name or mark | Retry                         |
|  [14]   | AWS, Azure, Google Cloud | DNS zone                               | Mark or name | Retry                         |
|  [15]   | Cloudflare, DigitalOcean | DNS zone                               | No mark      | Wait                          |
|  [16]   | Neon                     | PostgreSQL server                      | Name         | Wait                          |

If `apply` waits, take the request UUID from its message or `zirbana state inspect production`. Look for it in the supplier's console. Generated names omit the UUID's dashes. For a reserved address, compare creation times. Record the native ID and run `apply` again.

```sh
zirbana state settle production 0c9f6d0e-5f0e-4a0b-9d0e-3f8d2c7b1a55 --id i-0123456789abcdef0
zirbana apply production
```

At Hostinger, a purchase without an answer can leave a server that nobody set up. It lacks the host name of its order and is billed. `apply` names the purchases of the same plan that nobody set up, the last one first. `--id` sets the server up as ordered and gives it the host name.

Settle with `--absent` only once hPanel shows no purchase for the order. It also closes an order that waits for its payment, unless the account shows the server of that order. The report then names the risk, as a payment can settle hours later. While a purchase of the plan without an answer waits for its setup, the command refuses. Set it up or turn off its renewal in hPanel first.

Use [`--absent`](../../cli/README.md#043-order_without_answer) in place of `--id` only after confirming the supplier has no object for that request. The command asks the supplier once more and closes the request where it shows none. As suppliers can show a new object late, a recent order stays open, and the report says until when. A request that sent nothing is closed at once. The next `apply` orders again, and any overlooked object stays billable.

### [04.1]-[FAILED_ORDERS]

Accepted orders can fail later and leave a billable object. A step orders nothing more while such an object is left. It takes the object if the declaration names its ID, and otherwise lists each one with its request. `state inspect` shows the native ID when available. Remove the object or use `adopt` with its ID to take it over where supported. When creation succeeds but a later change fails, `apply` can continue with the object.

When `destroy` lists a separate failed order, pass its full address to [`--delete`](releases.md#07-removal). The `/order:<uuid>` suffix selects the request whose receipt identifies the object. This works for machines, disks, snapshots, images, reserved addresses, hosted PostgreSQL servers, DNS zones and tunnels. Removing a [failed machine order](machines.md#08-retirement) deletes its boot disk and leaves the current server in place. An object whose adoption failed was there before its environment, so `--delete` releases it and deletes nothing. To take it over after all, declare `adopt` with its ID.

## [05]-[COSTS]

`zirbana cost production` reads prices with each resource's login. A disk uses its own `credential` when set and otherwise inherits the machine's login. With `--billed-from` and `--billed-until`, the engine requests one statement for each account and credential prefix that the environment uses, also when it holds a database alone. [Cost](observability.md#05-cost) describes each supplier's figures and the [costs package](../../crates/cloud/costs/README.md) explains their breakdown.

## [06]-[NOT_BUILT]

- Bind a reusable login to its supplier account so a change of credentials cannot silently select another account
- Let inventory start from an account and location so a team can explore a running system before writing a definition
- Draft declarations from native identities and dependencies, leaving unread inputs for the operator to supply before adoption
- Report unsupported fields across an adoption draft before taking over any object, so partial management is an explicit choice
- Order hosted [buckets](object-storage.md#03-not_built) and [Valkey](caches-and-key-value.md#05-not_built) with a deployment, so far PostgreSQL alone
