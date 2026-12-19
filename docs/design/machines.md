# Machines and placement

## Three different requests

A machine can identify a Linux host by SSH, name an existing hosted instance, or request another machine. A catalog selection describes capacity and cost. Only an explicit provisioning request authorizes a purchase. Keep the provider account, native identifier, location and SSH identity associated with the machine across deployments. A stopped, unreachable or missing instance is different from a new request.

| Provider | Evidence available to the engine | Provisioning boundary |
| --- | --- | --- |
| Direct SSH | Login, kernel, architecture, CPU, memory, available pressure information, Docker identity and version | Use the existing host. A compatible Linux baseline can install missing prerequisites. |
| DigitalOcean | Regions, sizes, prices, account limits, Droplets and addresses | Existing hosts and explicit Droplet creation with startup recovery |
| AWS | EC2 instance types, offerings, quotas, usage, pricing and existing instance details | Plan and reach an existing instance |
| Google Cloud | Compute machine types, zones, quotas and existing instance details | Plan and reach an existing instance. Billing identification remains incomplete. |
| Microsoft Azure | SKU restrictions, quotas, retail meters, VMs, network interfaces and addresses | Plan and reach an existing VM |
| Hostinger | Plan catalog, data centers and existing VPS details | Inventory and existing hosts. Plans and locations alone cannot prove availability together. |

A lost reply to a Droplet create leaves a pending request. Look up its ownership tag and record a discovered provider identity before retrying. A returned ID, a completed provider action, a usable address, an authenticated SSH connection and completed first boot are separate milestones. An unrelated machine must retain its own result if another machine fails.

## Placement today

Resolve machine constraints against the workload, its image platforms and the services it must reach. Account for each process replica, container, daemon and service. Keep an unspecified limit visible. Prefer observed host facts to a vendor description. A purchased machine already consumes the provider's allocation. Do not charge that purchase again when comparing new capacity with remaining quota.

A host reachable by two names can share one running kernel or Docker daemon. Treat that collision as a placement conflict. A GPU count in a catalog establishes potential capacity. It cannot establish that a guest driver is loaded, an individual device is available or two consumers can use it independently. Do not schedule an accelerator request with unknown capacity.

Refuse an unsupported hosted form before acquiring a machine for it. Keep a retained volume on its assigned machine until there is a supported transfer. Price, quota, stock and actual machine capacity answer different questions. Preserve successful observations if a sibling call fails. Show partial evidence, its source and the constraint that remains undecidable.

## Required lifecycle

- For each provider, use the native API for adoption, purchase, resize, rebuild, disk attachment, address changes, network membership, shutdown, retirement and recovery. Bind every asynchronous operation to a provider receipt. Track subscriptions, orders, setup and cancellation separately where billing outlives a VM.
- Model paid and free limits at the account, region, zone and resource family that enforces them. Include disks, addresses, outbound traffic, snapshots and time commitments. Distinguish an estimate from actual billing and keep currency, meter and date together.
- Account for usable disk, memory pressure, reserved capacity, real accelerator devices and their current assignments. A count alone cannot reserve a particular GPU, partition or runtime. Support isolation for untrusted jobs and model servers.
- For K3s, distinguish control plane and worker requirements, upgrade order, persistent volumes, readiness, disruption budgets, autoscaling and drain. Preserve process identity and service bindings as the scheduler changes.
- Resolve regions by the actual location of compute and data. Separate cells for failure isolation. Carry residency through replicas, queues, backups, telemetry and restores. Evacuate a failed cell without accepting writes in two places.
