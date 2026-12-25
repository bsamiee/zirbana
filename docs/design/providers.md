# [PROVIDERS]

Zirbana works in your own accounts, with your credentials. This page says how it selects an account, what each supplier offers a deployment, and what happens when a supplier does not answer.

## [01]-[ACCOUNTS]

Credentials are environment variables of the process that runs `zirbana`. The engine takes the first complete row of a supplier, from top to bottom.

| [INDEX] | [SUPPLIER]    | [VARIABLES]                                                        | [OPTIONAL]             |
| :-----: | :------------ | :----------------------------------------------------------------- | :--------------------- |
|  [01]   | AWS           | `AWS_ACCESS_KEY_ID`, `AWS_SECRET_ACCESS_KEY`                       | `AWS_SESSION_TOKEN`    |
|  [02]   | AWS           | `AWS_ROLE_ARN`, `AWS_WEB_IDENTITY_TOKEN_FILE`                      |                        |
|  [03]   | Azure         | `AZURE_ACCESS_TOKEN`                                               | `AZURE_AUTHORITY_HOST` |
|  [04]   | Azure         | `AZURE_TENANT_ID`, `AZURE_CLIENT_ID`, `AZURE_CLIENT_SECRET`        | `AZURE_AUTHORITY_HOST` |
|  [05]   | Azure         | `AZURE_TENANT_ID`, `AZURE_CLIENT_ID`, `AZURE_FEDERATED_TOKEN_FILE` | `AZURE_AUTHORITY_HOST` |
|  [06]   | Google Cloud  | `GOOGLE_SERVICE_ACCOUNT_JSON`                                      |                        |
|  [07]   | Google Cloud  | `GOOGLE_EXTERNAL_ACCOUNT_JSON`                                     |                        |
|  [08]   | DigitalOcean  | `DIGITALOCEAN_TOKEN`                                               |                        |
|  [09]   | DigitalOcean  | `DIGITALOCEAN_ACCESS_TOKEN`                                        |                        |
|  [10]   | Hostinger     | `HOSTINGER_API_TOKEN`                                              |                        |
|  [11]   | Incus         | `INCUS_CLIENT_IDENTITY`                                            | `INCUS_SERVER_CA`      |
|  [12]   | Cloudflare    | `CLOUDFLARE_API_TOKEN`                                             |                        |
|  [13]   | Cloudflare R2 | `R2_ACCESS_KEY_ID`, `R2_SECRET_ACCESS_KEY`, `R2_ENDPOINT`          | `R2_SESSION_TOKEN`     |
|  [14]   | Backblaze B2  | `B2_APPLICATION_KEY_ID`, `B2_APPLICATION_KEY`                      |                        |
|  [15]   | S3-compatible | `S3_ACCESS_KEY_ID`, `S3_SECRET_ACCESS_KEY`                         | `S3_SESSION_TOKEN`     |
|  [16]   | Tailscale     | `TAILSCALE_API_KEY`                                                |                        |
|  [17]   | Tailscale     | `TAILSCALE_OAUTH_CLIENT_ID`, `TAILSCALE_OAUTH_CLIENT_SECRET`       |                        |
|  [18]   | NetBird       | `NETBIRD_TOKEN`                                                    |                        |

- `GOOGLE_*_JSON` and both Incus variables hold the text itself. `INCUS_CLIENT_IDENTITY` is a certificate with its key, in PEM
- `R2_ENDPOINT` is `https://<account>.r2.cloudflarestorage.com`
- `AZURE_AUTHORITY_HOST` selects the Azure cloud of the US government or of China
- Incus servers on a Unix socket need no credential

When none of its variables is set, these suppliers use the login of the computer. One variable of a pair alone turns that off, and the command names what is missing. Empty variables count as unset.

- AWS uses the default chain of its SDK, such as a profile or an instance role
- Azure uses the managed identity of the host, or else the login of its command line tools
- Google Cloud uses Application Default Credentials

[Compute](../../crates/cloud/compute/README.md#02-providers) lists the rights each credential needs.

With `doppler.project()` as the secret store, credentials come from the Doppler config alone, and no login is used. Only the credential of the [state store](definition.md#05-stores) can still come from the environment or a login.

To use a second account, state a prefix as `credential` on a machine, disk, snapshot, address, network, zone, store or service:

```ts
import { machine } from 'zirbana';
import { digitalocean } from 'zirbana/digitalocean';

export const web = machine('web', digitalocean.droplet({ region: 'fra1', size: 's-1vcpu-1gb', credential: 'CLIENT_A' }));
```

This machine reads `CLIENT_A_DIGITALOCEAN_TOKEN`, then `CLIENT_A_DIGITALOCEAN_ACCESS_TOKEN`, and nothing else. Names without the prefix and logins are never used for it. Disks and addresses take the prefix of their machine, and can attach only to a machine with the same one. Renaming the prefix of an ordered machine counts as [another account](machines.md#04-changes) and is refused.

Orders wait until the engine has read your quotas. On AWS, the credential needs read access to Service Quotas for that, and to all instances and capacity reservations of the region. On Google Cloud, newer machine families need Cloud Monitoring.

## [02]-[SUPPORT]

Deployments use this much of each supplier:

| [INDEX] | [SUPPLIER]   | [MACHINES] | [DISKS] | [ADDRESSES] | [NETWORKS] | [DNS] | [STATE_AND_BACKUPS] | [HOSTED]   |
| :-----: | :----------- | :--------: | :-----: | :---------: | :--------: | :---: | :------------------ | :--------- |
|  [01]   | AWS          |    Yes     |   Yes   |     Yes     |    Yes     |  Yes  | S3                  | No         |
|  [02]   | Azure        |    Yes     |   Yes   |     Yes     |    Yes     |  Yes  | Blob Storage        | No         |
|  [03]   | Google Cloud |    Yes     |   Yes   |     Yes     |    Yes     |  Yes  | Cloud Storage       | No         |
|  [04]   | DigitalOcean |    Yes     |   Yes   |     Yes     |    Yes     |  Yes  | `s3Compatible`      | PostgreSQL |
|  [05]   | Hostinger    |    Yes     |   No    |     No      |     No     |  No   | No                  | No         |
|  [06]   | Incus        |    Yes     |   Yes   |     No      |     No     |  No   | No                  | No         |
|  [07]   | Cloudflare   |     No     |   No    |     No      |  Tunnels   |  Yes  | R2                  | No         |

Definitions also accept RDS, Azure Flexible Server, Cloud SQL and hosted buckets. `plan` prints the price of such a database, and `apply` [withholds what depends on it](../SHAPE.md#02-unsupported_choices). The [managed databases](../../crates/databases/managed-databases/README.md) and [object storage](../../crates/storage/object-storage/README.md) packages can create them from Rust code.

## [03]-[OWNERSHIP]

Objects that the engine creates or adopts carry `owning-request` with the ID of their order. AWS, Azure and Google Cloud hold it as a tag or label, DigitalOcean as the tag `owning-request:<id>`, and Incus as `user.owning-request`. Hostinger has no tags, and the server gets the host name `vm-<id>.internal`. Renaming it there takes the mark away.

The record of an object also names the account it was made in. When a credential opens another account, the object is not there, and `destroy` answers with a failure and keeps the record. It forgets an object only when its own account no longer has it. Hostinger names no account to its callers, so with a token of another Hostinger account a server looks deleted.

Before a change or removal, the engine reads the object. It refuses when the native ID now belongs to another object, or when the mark is missing or names another order. Leave the mark in place, or the engine can no longer change its own object.

Some objects take no mark, such as reserved addresses of DigitalOcean and networks of Google Cloud. Their recorded ID alone identifies them. When you adopt such an address, `destroy` never deletes it.

`state inspect` lists what an environment owns. Before the first `existing` or `adopt` in an account, `plan` lists [what that account holds](definition.md#03-existing_objects).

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

Orders are sent again only where that cannot make a second object. AWS answers the same token with the first server or disk. Every other supplier refuses a second object of the same name.

Where `apply` waits, it prints the ID of the order. Look for that ID in the supplier's console, where names spell it without dashes. For a reserved address, compare creation times. Then record the result with [`state settle`](../../cli/README.md#043-order_without_answer).

At Hostinger, a server whose order lost its reply can wait for setup in hPanel. Set it up there with the host name `vm-<id>.internal`, and the next `apply` continues with it.

`--absent` is the one way to pay twice. It lets `apply` order again. If the first order did succeed, you own both objects, and the engine knows only the second.

- Orders that the supplier refused made nothing, and the next `apply` sends a new one
- Other changes, such as a new size or an attachment, need no decision. The next `apply` reads the object and sends what is missing

## [05]-[COSTS]

`zirbana cost production` prints the price of each declared size. With `--billed-from` and `--billed-until`, it also reads what the accounts were charged. That statement covers the whole account, subscription or project, other systems included.

- Google Cloud says whether billing is enabled and lists no charges
- Hostinger lists subscriptions with their renewal price and date, and no charges
- SSH and Incus machines have no statement

AWS bills $0.01 for each page of the report. The [costs package](../../crates/cloud/costs/README.md) says how far each supplier breaks its charges down.
