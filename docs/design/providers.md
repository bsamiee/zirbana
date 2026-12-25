# [PROVIDERS]

Zirbana works in your own accounts, with your credentials.

## [01]-[ACCOUNTS]

Credentials are environment variables of the process that runs `zirbana`. The engine takes the first complete row of a supplier, from top to bottom.

| [INDEX] | [SUPPLIER]    | [VARIABLES]                                                        | [OPTIONAL]             |
| :-----: | :------------ | :----------------------------------------------------------------- | :--------------------- |
|  [01]   | AWS           | `AWS_ACCESS_KEY_ID`, `AWS_SECRET_ACCESS_KEY`                       | `AWS_SESSION_TOKEN`    |
|  [02]   | AWS           | `AWS_ROLE_ARN`, `AWS_WEB_IDENTITY_TOKEN_FILE`                      |                        |
|  [03]   | Azure         | `AZURE_ACCESS_TOKEN`                                               | `AZURE_AUTHORITY_HOST` |
|  [04]   | Azure         | `AZURE_TENANT_ID`, `AZURE_CLIENT_ID`, `AZURE_CLIENT_SECRET`        | `AZURE_AUTHORITY_HOST` |
|  [05]   | Azure         | `AZURE_TENANT_ID`, `AZURE_CLIENT_ID`, `AZURE_FEDERATED_TOKEN_FILE` | `AZURE_AUTHORITY_HOST` |
|  [06]   | Azure         | `AZURE_CLIENT_ID`                                                  | `AZURE_AUTHORITY_HOST` |
|  [07]   | Google Cloud  | `GOOGLE_SERVICE_ACCOUNT_JSON`                                      |                        |
|  [08]   | Google Cloud  | `GOOGLE_EXTERNAL_ACCOUNT_JSON`                                     |                        |
|  [09]   | DigitalOcean  | `DIGITALOCEAN_TOKEN`                                               |                        |
|  [10]   | DigitalOcean  | `DIGITALOCEAN_ACCESS_TOKEN`                                        |                        |
|  [11]   | Hostinger     | `HOSTINGER_API_TOKEN`                                              |                        |
|  [12]   | Incus         | `INCUS_CLIENT_IDENTITY`                                            | `INCUS_SERVER_CA`      |
|  [13]   | Cloudflare    | `CLOUDFLARE_API_TOKEN`                                             |                        |
|  [14]   | Cloudflare R2 | `R2_ACCESS_KEY_ID`, `R2_SECRET_ACCESS_KEY`, `R2_ENDPOINT`          | `R2_SESSION_TOKEN`     |
|  [15]   | Backblaze B2  | `B2_APPLICATION_KEY_ID`, `B2_APPLICATION_KEY`                      |                        |
|  [16]   | S3-compatible | `S3_ACCESS_KEY_ID`, `S3_SECRET_ACCESS_KEY`                         | `S3_SESSION_TOKEN`     |
|  [17]   | Tailscale     | `TAILSCALE_API_KEY`                                                |                        |
|  [18]   | Tailscale     | `TAILSCALE_OAUTH_CLIENT_ID`, `TAILSCALE_OAUTH_CLIENT_SECRET`       |                        |
|  [19]   | NetBird       | `NETBIRD_TOKEN`                                                    |                        |

- `GOOGLE_*_JSON` and both Incus variables hold the text itself. `INCUS_CLIENT_IDENTITY` is a certificate with its key, in PEM
- `R2_ENDPOINT` is `https://<account>.r2.cloudflarestorage.com`
- `hosted` with R2 also needs `CLOUDFLARE_API_TOKEN`, as Cloudflare's own API alone tells who reads a bucket
- `AZURE_CLIENT_ID` alone is a user-assigned identity of the Azure host that runs `zirbana`. It also works from Doppler and under a `credential`
- When you forget `AZURE_CLIENT_SECRET`, the client ID counts as such an identity, and the sign-in fails
- `AZURE_AUTHORITY_HOST` selects the Azure cloud of the US government or of China

When none of its variables is set, these suppliers use the login of the computer. One variable of a pair alone turns that off.
- AWS uses the default chain of its SDK, such as a profile or an instance role
- Azure uses the system-assigned identity of the host, or else the login of its command line tools
- Google Cloud uses Application Default Credentials

[Compute](../../crates/cloud/compute/README.md#02-providers) lists the rights each credential needs. Grant those for quotas too, as an order waits until the engine has read them.

With `doppler.project()` as the secret store, credentials come from the Doppler config alone, and no login is used. Only the credential of the [state store](definition.md#05-stores) can still come from the environment or a login.

To use a second account, state a prefix as `credential` on a machine, disk, snapshot, address, network, zone, store or service:

```ts
import { machine } from 'zirbana';
import { digitalocean } from 'zirbana/digitalocean';

export const web = machine('web', digitalocean.droplet({ region: 'fra1', size: 's-1vcpu-1gb', credential: 'CLIENT_A' }));
```

This machine reads `CLIENT_A_DIGITALOCEAN_TOKEN` or `CLIENT_A_DIGITALOCEAN_ACCESS_TOKEN`. Names without the prefix and logins are never used for it. Another prefix on an ordered machine counts as another account and is refused, so keep the first one.

## [02]-[SUPPORT]

Deployments use this much of each supplier:

| [INDEX] | [SUPPLIER]   | [MACHINES] | [DISKS] | [ADDRESSES] | [NETWORKS] | [DNS] | [STATE_AND_BACKUPS] | [HOSTED]   |
| :-----: | :----------- | :--------: | :-----: | :---------: | :--------: | :---: | :------------------ | :--------- |
|  [01]   | AWS          |    Yes     |   Yes   |     Yes     |    Yes     |  Yes  | S3                  | PostgreSQL |
|  [02]   | Azure        |    Yes     |   Yes   |     Yes     |    Yes     |  Yes  | Blob Storage        | PostgreSQL |
|  [03]   | Google Cloud |    Yes     |   Yes   |     Yes     |    Yes     |  Yes  | Cloud Storage       | PostgreSQL |
|  [04]   | DigitalOcean |    Yes     |   Yes   |     Yes     |    Yes     |  Yes  | `s3Compatible`      | PostgreSQL |
|  [05]   | Hostinger    |    Yes     |   No    |     No      |     No     |  No   | No                  | No         |
|  [06]   | Incus        |    Yes     |   Yes   |     No      |     No     |  No   | No                  | No         |
|  [07]   | Cloudflare   |     No     |   No    |     No      |  Tunnels   |  Yes  | R2                  | No         |

Definitions also accept hosted buckets, which a deployment [does not create](../SHAPE.md#02-unsupported_choices). The package for [object storage](../../crates/storage/object-storage/README.md) does so from Rust code. [Hosted servers](postgresql.md#06-hosted_servers) says what PostgreSQL gets from each supplier.

Definitions name the suppliers of this table alone. Rust code orders machines, disks and addresses at any other company through [its own account type](../../crates/cloud/accounts/README.md#06-add_a_supplier), with the same marks, records and refusals. Unless that code states otherwise, IDs that differ in case name different objects, and an address moves only after you unassign it. If that is wrong for a company, changes are refused, and none reaches the object of somebody else.

## [03]-[OWNERSHIP]

Objects that the engine creates or adopts carry `owning-request` with the ID of their order. AWS, Azure and Google Cloud hold it as a tag or label, DigitalOcean as the tag `owning-request:<id>`, and Incus as `user.owning-request`. A clone at Cloud SQL copies every label of its source, so the mark that counts there is `owning-request-<hash of the server's name>`. Hostinger has no tags, and the server gets the host name `vm-<id>.internal`. DNS records hold it in their comment at Cloudflare, and in their metadata at Azure. When an environment lets go of an object, the ID in its mark becomes all zeros, which names nobody. When its state is lost, the marks stay, and [`mark`](definition.md#032-lost_state) takes the objects back.

Each record of an object also names the account it was made in. When a credential opens another account, the object is not there, and `destroy` answers with a failure and keeps the record. It forgets an object only when its own account no longer has it. `plan` refuses a network whose record names another account, as `apply` would order a second one there. Hostinger names no account to its callers, so with a token of another Hostinger account a server looks deleted.

Leave the mark in place, and the host name at Hostinger too. The engine changes and removes only an object that still has the recorded ID and mark, as anything else can belong to somebody else.

Some objects take no mark, such as reserved addresses of DigitalOcean and networks of Google Cloud. Their recorded ID alone identifies them. Make sure that no other project uses such an object before you name it with `destroy --delete`.

## [04]-[LOST_REPLIES]

Suppliers can accept an order and lose the reply. The engine saves the ID of an order before it sends it, and the next `apply` looks for the object by that ID. When the object is there, `apply` continues with it. When it is not, the supplier decides:

| [INDEX] | [SUPPLIER]          | [OBJECT]                               | [FOUND_BY]   | [NOT_FOUND]                                 |
| :-----: | :------------------ | :------------------------------------- | :----------- | :------------------------------------------ |
|  [01]   | AWS                 | Server, disk                           | Tag          | Sent again for 12 hours, then waits for you |
|  [02]   | AWS                 | Image                                  | Tag          | Sent again                                  |
|  [03]   | AWS                 | Snapshot, address                      | Tag          | Waits for you                               |
|  [04]   | Azure, Google Cloud | Server, disk, snapshot, image, address | Name         | Sent again                                  |
|  [05]   | Incus               | Server, disk, snapshot                 | Name         | Sent again                                  |
|  [06]   | Incus               | Image                                  | Mark         | Waits for you                               |
|  [07]   | DigitalOcean        | Disk, PostgreSQL server                | Tag          | Sent again                                  |
|  [08]   | DigitalOcean        | Server, snapshot, image                | Tag          | Waits for you                               |
|  [09]   | DigitalOcean        | Reserved address                       | Nothing      | Waits for you                               |
|  [10]   | Hostinger           | Server                                 | Host name    | Waits for you                               |
|  [11]   | Cloudflare          | Tunnel                                 | Name         | Sent again                                  |
|  [12]   | All                 | Network, subnet, peering, NAT gateway  | Mark or name | Waits for you                               |

Orders are sent again only where that cannot make a second object, as the supplier returns the first one or refuses its name.

Where `apply` waits, it prints the ID of the order. Look for that ID in the supplier's console, where names spell it without dashes. For a reserved address, compare creation times. Then record the result with [`state settle`](../../cli/README.md#043-order_without_answer).

At Hostinger, a server whose order lost its reply can wait for setup in hPanel. Set it up there with the host name `vm-<id>.internal`, and the next `apply` continues with it.

Suppliers can also accept an order and fail it later, and the object it left can cost money. `state inspect` prints its ID. The next `apply` never uses what the supplier declared failed, such as a disk whose copy is incomplete. It names the object and the reason until you delete it, or take it as it is with `adopt` and its ID. When the order succeeded and only a later change was refused, `apply` goes on with the object. `destroy` deletes either. A server goes once `retireMachines` names it with that ID.

`--absent` is the one way to pay twice. If the first order did succeed, you own both objects, and the engine knows only the second.

## [05]-[COSTS]

`zirbana cost production` prints the price of each declared size. With `--billed-from` and `--billed-until`, it also reads what the accounts were charged. That statement covers the whole account, subscription or project, other systems included.

Google Cloud lists charges in a BigQuery export alone, which you name as [`billingExports`](observability.md#05-cost). Hostinger lists none, and AWS bills $0.01 for each page of the report. The [costs package](../../crates/cloud/costs/README.md) says how far each supplier breaks its charges down.
