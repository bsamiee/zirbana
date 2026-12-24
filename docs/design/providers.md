# [PROVIDERS]

Provider resources use native identities, fields and lifecycle receipts. Account selection happens independently for each resource, including compute, state, backups and access.

[Accounts](../../crates/cloud/accounts/README.md) states one contract to discover, adopt, change and remove a resource. [Compute](../../crates/cloud/compute/README.md) and [managed databases](../../crates/databases/managed-databases/README.md) follow it. Raw resources and import use the target contract below.

## [01]-[ACCOUNTS]

Environments can name accounts by supplier. Resources can override the account without changing the supplier. If omitted, resolve an unambiguous identity from the provider's SDK or environment. Account location scopes requests and sets the default location. Inventory and state retain native account, project, subscription or organization ID and cloud partition.

| [INDEX] | [SUPPLIER]   | [CREDENTIAL_SOURCES]                           |
| :-----: | :----------- | :--------------------------------------------- |
|  [01]   | AWS          | SDK chain, federated role or instance profile  |
|  [02]   | Google Cloud | Application Default Credentials and federation |
|  [03]   | Azure        | Workload identity, managed identity or secret  |
|  [04]   | DigitalOcean | Scoped API token                               |
|  [05]   | Cloudflare   | Scoped API token and selected account          |
|  [06]   | Incus        | Unix socket or client certificate              |

Resolve credentials to the selected account before observing or changing resources. Retain removed accounts in state while they own resources. Keep access references and native IDs for recovery and removal.

## [02]-[OBSERVATION_AND_OWNERSHIP]

- Read native identity, effective fields, revision, owner and readiness. Distinguish missing, inaccessible and unsupported results
- Compare declared fields and required invariants. Preserve foreign fields and leave native defaults unclaimed
- Ownership joins the recorded immutable ID with a provider mark where supported. A name alone cannot establish ownership
- Read outputs of an existing resource without claiming ownership
- Adopt an observed resource and plan configuration changes separately
- Apply native revisions or comparable preconditions to mutations. Report unresolved concurrency limits when unavailable

## [03]-[REQUEST_RECOVERY]

Record the request identity before submission, the native receipt before polling and the observed result before releasing dependents. After a lost reply, recover by operation receipt, by a still-valid request token or by a uniquely attributable owner mark. A timeout leaves the result unknown. Absence in an eventually consistent listing leaves it unknown too.

| [INDEX] | [NATIVE_MECHANISM]     | [EXAMPLE]                       | [REPEATED_REQUEST]                 |
| :-----: | :--------------------- | :------------------------------ | :--------------------------------- |
|  [01]   | Expiring request token | Cloud Control API `ClientToken` | Repeat inside its validity window  |
|  [02]   | Chosen resource ID     | ARM resource `PUT`              | Read first and apply conditionally |
|  [03]   | Unique scoped name     | Incus instance in its project   | Read and compare owner and fields  |
|  [04]   | Owner mark only        | DigitalOcean Droplet tag        | Find the owned object if visible   |

Once a request cannot safely be repeated, its recorded state blocks a second mutation until receipt, authoritative read or operator resolution establishes the first outcome. A single-use output lost with a reply needs a distinct credential replacement operation. The engine does not create another billable object to recover a missing response. Per-account work follows quota scope and native polling guidance, including `Retry-After`.

Use [Cloud Control API](https://docs.aws.amazon.com/cloudcontrolapi/latest/APIReference/API_CreateResource.html) for token and receipt semantics.

## [04]-[RAW_RESOURCES]

Native properties merge into the provider request under its schema and ownership rules. Refuse conflicts with required identity, account, locality or data guarantees. Raw resources expose the same lifecycle for supported native types.

| [INDEX] | [SUPPLIER]   | [TYPE_EXAMPLE]                    | [SCHEMA_AND_OPERATIONS]                   |
| :-----: | :----------- | :-------------------------------- | :---------------------------------------- |
|  [01]   | AWS          | `AWS::SQS::Queue`                 | CloudFormation registry and Cloud Control |
|  [02]   | Google Cloud | `pubsub.v1.projects.topics`       | API Discovery and method bindings         |
|  [03]   | Azure        | `Microsoft.ServiceBus/namespaces` | ARM resource schema and operations        |
|  [04]   | Kubernetes   | `apps/v1/Deployment`              | Cluster OpenAPI and field management      |

Provider modules implement creation, reads, updates, deletion and recovery for supported schema entries and report absent operations. Read-only outputs become typed references. Plan replacements for create-only fields and require a supported move for data. Compare write-only fields through native versions or sealed records. Plans name fields and sensitivity while withholding values.

Clients use maintained SDKs and pinned provider specifications. Generated API calls preserve response headers, status, pagination and operation URLs. An open protocol can supply the contract directly.

## [05]-[IMPORT_AND_COST]

Inventory lists owned, foreign, unmanaged and retained resources, with scope and unreadable results. Import emits adoptable declarations and references for observed dependencies. It retains native distinctions that affect convergence and names fields an operator must supply from elsewhere. An import plan separates ownership changes from any proposed infrastructure update. Removal follows recorded dependency order and keeps data and prepaid commitments visible until their separate retirement.

Prices specify meter, region, currency, term and observation date. Separate recurring cost, one-time purchases or transfers, usage rates and forecasts. The account owns shared allowances and commitments. Unknown quantity or rate stays unknown. Observed charges use FOCUS dimensions where available and retain unattributed amounts. A stopped machine, reserved address or retained disk remains in the estimate when the supplier bills it.
