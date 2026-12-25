# [MACHINES]

Owned hosts, rented machines and their independently retained storage and addresses. Placement uses real host facts and capacity.

Current provider operations and scheduler inputs are documented by their packages. Machine preparation and evacuation below specify the target. [Compute package](../../crates/cloud/compute/README.md) · [Placement package](../../crates/infrastructure/placement/README.md)

## [01]-[IDENTITY_AND_ACQUISITION]

`ssh` uses a company-owned host. A provider machine value can reference an existing native ID, adopt one or request new capacity. A purchase requires a declared provider, account scope and offer. VM type, available region or zone, allowance remaining, live stock and billed price are independent observations. Plans state source and age for each. Placement cannot use a catalog entry as evidence of an attached accelerator or free disk.

| [INDEX] | [SUPPLIER]     | [FIRST_BOOT_MECHANISM]        | [LOCATION]                   |
| :-----: | :------------- | :---------------------------- | :--------------------------- |
|  [01]   | SSH            | Existing login                | Declared location            |
|  [02]   | Incus          | Cloud-init where enabled      | Incus project and member     |
|  [03]   | AWS EC2        | Launch user data              | Region and zone              |
|  [04]   | Compute Engine | Guest metadata and OS Login   | Region and zone              |
|  [05]   | Azure VM       | Custom data or image settings | Region and zone              |
|  [06]   | DigitalOcean   | Cloud-init user data          | Region                       |
|  [07]   | Hostinger      | Provider post-install script  | Data center and prepaid term |

OVHcloud, Scaleway, Vultr and Linode belong to the same lifecycle through their own modules. Detect documented location and SKU constraints per purchase. A native access prerequisite belongs in the plan. Optional provider services, public addresses and paid network resources require a declared selection.

## [02]-[HOST_PREPARATION]

1. Recover the submitted order by its request identity and record the provider machine ID
2. Wait for its provider action and intended endpoints, then establish the declared SSH identity and complete first boot
3. Observe Linux, architecture, CPU, memory, filesystems, devices and Docker identity
4. Install the pinned runtime where required, configure the machine agent and reconcile the owned files and services

Preserve host identity across subsequent SSH sessions, including a jump route. A first-boot read or enrollment reply and a reachable SSH socket establish different facts. Recovery resumes on the recorded machine. Changes to the SSH or network path preserve a recovery connection or a timed restoration of the prior configuration. Removal on an external host releases the engine's own units and configuration.

- SSH, file transfer, remote Docker and interactive access share the machine connection with independent streams
- SSH agents and certificates can supply login identity. Known host keys or authorities identify hosts
- Report declarations that resolve to the same kernel or Docker Engine before allocating workloads

## [03]-[STORAGE_AND_ADDRESSES]

Independent disk and address records retain resource ID, location, attachments and owner. Attachment requires compatible placement and a matching filesystem or service identity. Resizing a volume updates the provider, block device and filesystem in that order. Compare required capacity with each step's observed limits. A change to availability zone, storage backend or filesystem format can require a transfer.

Plans list machine, disk, image, snapshot, reserved address and billing changes separately. Replacements reattach data where location and access mode allow it. Otherwise, plan a service move. Keep the storage identity when it is unavailable. [Service movement](backup-and-movement.md)

## [04]-[PLACEMENT]

1. Filter by declared placement, image platform, reachability, device availability and location of held storage
2. Solve under observed CPU, memory, device, storage and quota demand, including infrastructure overhead
3. Prefer a feasible retained assignment and spread replicas by failure domain where the selected policy requires it
4. Record the assignment and compare actual capacity before starting it

Placement reserves the memory that processes and daemons state, and a fixed amount for each service. A shortage names every workload with the memory it takes. Services that already run yield to the workloads that run beside them, so a deployment that adds nothing is not refused for them. After placement, the PostgreSQL servers of a machine share what is left. [PostgreSQL](postgresql.md)

Reports include unbounded requests, partial evidence, shortages and workload dependencies. An available offer contributes no local resources until observed after allocation. Multi-tenant GPU placement distinguishes whole devices, supported partition profiles and time-sharing. Use runtime-reported devices and CDI where supported. A Mac or a hosted target needs an accelerator implementation compatible with the workload, or a refusal names the missing capability.

## [05]-[CHANGES]

| [INDEX] | [CHANGE]  | [EFFECT]                                                 |
| :-----: | :-------- | :------------------------------------------------------- |
|  [01]   | Grow      | Acquire or resize capacity with the recorded offer       |
|  [02]   | Patch     | Move affected replicas and reboot inside maintenance     |
|  [03]   | Replace   | Prepare new capacity, transfer attachments and drain     |
|  [04]   | Host lost | Move stateless copies and follow stateful recovery rules |
|  [05]   | Remove    | Drain, detach retained assets and remove owned compute   |
|  [06]   | Prepaid   | Apply explicit renewal or cancellation and report term   |

Replacements that need the old native name can use another provider name or plan an interruption and recovery. Retire unreachable hosts after accounting for ownership, disks and network attachments. Quota remains consumed until the supplier releases it.
