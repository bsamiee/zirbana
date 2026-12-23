# [PROVIDERS]

Provider accounts, guarantees of each resource's lifecycle, resources outside the catalog, import, and cost.

## [01]-[ACCOUNTS]

```ts
const live = aws.account('live', { id: '222222222222', region: 'eu-central-1', role: 'zirbana-deploy' });
const labs = digitalocean.account('labs', { region: 'fra1' });

environment('production', {
    accounts: [live, labs],
    machines: [digitalocean.droplet('worker', { size: 's-4vcpu-8gb', account: labs })],
    services: { postgres: aws.rds({ class: 'db.m8g.large', properties: { MonitoringInterval: 60 } }) },
    resources: [aws.resource('jobs', 'AWS::SQS::Queue', { VisibilityTimeout: 30 })],
});
```

| [INDEX] | [PROVIDER]   | [CREDENTIAL]                                                 | [WITHOUT_A_STORED_KEY]            |
| :-----: | :----------- | :----------------------------------------------------------- | :-------------------------------- |
|  [01]   | AWS          | SDK credential chain                                         | OIDC role, instance profile       |
|  [02]   | Google Cloud | Application Default Credentials                              | Workload Identity Federation      |
|  [03]   | Azure        | `AZURE_CLIENT_ID`, `AZURE_TENANT_ID`                         | Federated token, managed identity |
|  [04]   | DigitalOcean | `DIGITALOCEAN_ACCESS_TOKEN`                                  | None                              |
|  [05]   | Cloudflare   | `CLOUDFLARE_API_TOKEN`                                       | None                              |
|  [06]   | Tailscale    | `TAILSCALE_OAUTH_CLIENT_ID`, `TAILSCALE_OAUTH_CLIENT_SECRET` | Workload identity federation      |
|  [07]   | Incus        | Client certificate                                           | OIDC                              |

- Providers with one account need no entry. Their variables name it, and a token reaching more than one account is refused with the list
- Second accounts at one provider read the same variables behind their name (`LABS_DIGITALOCEAN_ACCESS_TOKEN`)
- Azure Government and China are selected by `AZURE_AUTHORITY_HOST` of each account, AWS partitions by the region
- Credentials for a different account `id` stop the plan before any read of resources
- Account credentials stay until every resource recorded under them is deleted

## [02]-[LIFECYCLE]

1. Intent is recorded with a request identity, then its call is sent with the owner's mark
2. Provider's receipt (operation URL, action ID, request token) is recorded before polling starts
3. Polling follows the provider's status and `Retry-After` until a resource is ready, then a read records its identity and fields
4. Timeouts leave the operation unresolved. Later runs finish it by the guarantee below

| [INDEX] | [PROVIDER]   | [REPEATED_REQUEST]                             | [AFTER_A_LOST_REPLY]                                    |
| :-----: | :----------- | :--------------------------------------------- | :------------------------------------------------------ |
|  [01]   | AWS          | `ClientToken`, 36 hours on Cloud Control       | Same request and token, then `GetResourceRequestStatus` |
|  [02]   | Google Cloud | `requestId`, unique names                      | Same request, then a read by name                       |
|  [03]   | Azure        | `PUT` at a chosen resource ID                  | Read of that ID, then the same `PUT`                    |
|  [04]   | Kubernetes   | Server-side apply by name                      | Same apply                                              |
|  [05]   | Incus        | Name unique in its project, 409 on a repeat    | Read by name and its `user.*` keys                      |
|  [06]   | DigitalOcean | None, owner tag readable by list               | List by tag, create when absent                         |
|  [07]   | Cloudflare   | None, `comment` or rule `ref` readable by list | List by mark, create when absent                        |
|  [08]   | Hostinger    | None                                           | Stop, print the order and matching machines             |

- Marks hold project, environment and address as AWS and Azure tags, Google Cloud labels, DigitalOcean tags or Incus `user.*` keys
- Kinds without marks (Route 53 records) are owned by their recorded ID. Names prove nothing
- Azure subnets hold no tags, and a tag on their network names each owner
- DigitalOcean reserved IPv4 addresses are created assigned to their Droplet, and its `address:<owner>` tag finds them after a lost reply
- Secrets returned once are sealed by the operation receiving them. Losing one plans a replacement a person approves
- Concurrency follows each account's quota. HTTP 429 holds every call of the scope that answered

## [03]-[CHANGES]

| [INDEX] | [EVENT]                          | [ENGINE]                                                                                  |
| :-----: | :------------------------------- | :---------------------------------------------------------------------------------------- |
|  [01]   | Declared field differs           | Updates it under the provider's condition (`ETag`, `labelFingerprint`, `resourceVersion`) |
|  [02]   | Create-only field differs        | Plans a replacement. Kinds holding data are refused, naming the move that keeps it        |
|  [03]   | Field changed outside            | `drift` prints declared, last applied and observed values                                 |
|  [04]   | Undeclared field changed         | Leaves it                                                                                 |
|  [05]   | `adopt(id)`                      | Writes the owner's mark, records its fields, changes declared ones alone                  |
|  [06]   | `existing(id)`                   | Reads outputs and never writes                                                            |
|  [07]   | Declaration removed              | Deletes in reverse of recorded dependencies, after comparing owner and immutable ID       |
|  [08]   | Removed resource holds data      | Keeps it until `destroy --delete` names it, and `inventory` lists its price               |
|  [09]   | Resource missing at the provider | Plans a create. Unreadable differs from missing and stops dependents                      |

## [04]-[CLIENTS]

- AWS, Google Cloud, Fastly and Resend publish Rust SDKs, Azure for its data services alone. Other clients are generated from a pinned specification
- Generation selects the operations a module calls, and a changed specification fails to compile where it is used
- Generated calls return status, headers and typed body, since `Azure-AsyncOperation` and `ETag` arrive as headers
- Providers with a protocol and no specification (APNs, ACME) have a client written from the protocol

## [05]-[RAW_RESOURCES]

`properties` on a service value and `<provider>.resource` take the provider's own field names, checked against its schema:

| [INDEX] | [PROVIDER]      | [TYPE]                            | [SCHEMA]                                                              |
| :-----: | :-------------- | :-------------------------------- | :-------------------------------------------------------------------- |
|  [01]   | AWS             | `AWS::SQS::Queue`                 | CloudFormation registry: create-only, read-only and write-only fields |
|  [02]   | Google Cloud    | `pubsub.v1.projects.topics`       | Discovery document of the API                                         |
|  [03]   | Azure           | `Microsoft.ServiceBus/namespaces` | ARM specification: `x-ms-mutability`, `x-ms-secret`                   |
|  [04]   | Kubernetes      | `apps/v1/Deployment`              | Cluster's OpenAPI document, custom resources included                 |
|  [05]   | Other providers | Path of its OpenAPI document      | Create, read, update and delete operations of that path               |

- OpenAPI documents name no create-only fields. `replace: ['region']` on the resource states them
- Write-only fields are compared by a keyed fingerprint, so rotation shows and the value does not
- Outputs are fields of the read model (`jobs.QueueUrl`), usable wherever text is

## [06]-[IMPORT]

- `zirbana inventory live` lists an account's resources as owned here, owned by another project, unmanaged, or orphaned by a removed declaration
- `zirbana import live` writes unmanaged resources as a definition of `adopt` values. Provider defaults are omitted and IDs become references
- Plans of an imported definition change nothing but marks. Secrets a provider never returns are listed by variable name

## [07]-[COST]

- Every operation holds its monthly change with currency, meter and price date. Usage without a history shows its unit price
- Prices come from AWS Price List, Google Cloud Billing Catalog, Azure Retail Prices and the size lists of other providers
- Charges are stored in FOCUS columns, and a later plan prints how far the last estimate was from them
- Free allowances and commitments count once per account. Stopped machines, idle addresses and kept disks stay in the total
