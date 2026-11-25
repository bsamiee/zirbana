BASE: `01a8f6b4653521859ce67096aafbcf5ba8dea128`  
TARGET: `docs/research/phase-07-plan.md` — S1–S20 and decisions [new-1]–[new-9]  
MODE: `draft adversary`

# Verdict: overturn

Overturn the reconciliation, release, and recovery boundaries before building their slices. Keep the proposed Docker, BuildKit, SSH, OpenTofu, and CoreDNS foundations.

The principal defect is that the plan treats individually successful operations as proof of a successful system. A bucket lock, pushed image, reloaded proxy file, and completed backup each establish substantially less than the release and recovery guarantees the product promises.

## 1. Findings, ranked by harm

### F1 · fault · coupling — Unit locks do not protect a reconciliation

`phase-07-plan.md:276,319,407–408,619`; [new-1]; `ARCHITECTURE.md:135,156`

The per-unit credential records eliminate concurrent writes to one credential object but do not protect dependencies between units.

A run applies account generation A and releases its lock. A second run applies generation B. The first run then applies an app using A's outputs. Every conditional lock succeeds, yet the resulting backend combines incompatible generations.

There is a second instance of this fault. The apps units are per app, but the release record, structure changes, and rollback target are per environment. Two app units can independently hold their locks while changing the same environment's release state.

**Replacement for [new-1]:**

> Generated credentials and provider state belong to their owning unit. A reconciliation holds the backend's mutation lock across its dependent units and publishes one identified environment release outcome. An interrupted reconciliation records its unfinished generation, and a later reconciliation resumes or reconciles it before advancing that generation.

A backend lock sacrifices concurrent mutations within one backend. Optimistic generation checks could recover that concurrency, but would require dependency validation, coordinated release records, and recoverable partial commits. The simpler lock should be the first implementation.

The bucket race does not prove this property.

### F2 · fault · missing-join — OpenTofu state can disappear with its runner

`phase-07-plan.md:203,310–312`; `ARCHITECTURE.md:150–151`

Running OpenTofu against a downloaded local state file and uploading it afterward creates an unrecoverable interval between a vendor resource's creation and the upload of its resource ID.

A terminated CI runner can leave a machine or bucket without its corresponding remote state. The next plan cannot reliably discover ownership, precisely the reason ARCH:104 gives for keeping OpenTofu state.

OpenTofu already supplies remote state backends and native conditional S3 locking. Its [state backend documentation](https://opentofu.org/docs/language/state/backends/) also distinguishes failed remote persistence from successful resource application.

**Replacement:**

> OpenTofu persists each unit's state through a remote backend during its operation, under the engine's reconciliation lock. The engine retains the unit's state lineage and serial and handles failed state persistence as an unfinished reconciliation.

Trial the native [S3 backend](https://opentofu.org/docs/language/settings/backends/s3/) first. Its compatibility with the selected object store remains to be established. The HTTP backend is the stronger alternative if the engine must mediate state storage.

The current create–drift–correct trial needs an interruption between resource creation and completion, followed by reconciliation from a different runner.

### F3 · fault · wrong-fact — The store and bucket signer are not settled

`phase-07-plan.md:157–159,267–275,450,598–602`; STANDARD rows [24], [44], [169]

The supplied trial supersedes the plan:

| Operation                                  | R2                                | B2         |
| :----------------------------------------- | :-------------------------------- | :--------- |
| Twenty two-writer conditional-create races | One 200, one 412 per race         | Both 501   |
| Conditional overwrite                      | Correct stale/current distinction | 501        |
| Stale conditional deletion                 | 412                               | 501        |
| Presigned bucket configuration reads       | 400 on tested routes              | 200 or 404 |

Backblaze's [PutObject reference](https://www.backblaze.com/apidocs/s3-put-object) still documents no conditional-write headers. Hetzner's [supported operations](https://docs.hetzner.com/storage/object-storage/supported-actions/) explicitly exclude conditional operations on versioned buckets.

The recommended `rusty-s3` 0.12.0 cannot supply the alternative bucket-request signing form. Its installed `src/signing/mod.rs:17–36,51–63` describes and returns a presigned URL.

**Replacement:**

- Make R2 the demonstrated store form. Keep B2 as a backup target.
- Change SHAPE:92 and :262 and corresponding research examples.
- Admit a further store form only after a retained test proves the complete lock lifecycle.
- Separate the settled object operations from the unsettled bucket configuration operations. Keep STANDARD [169] open.

The plan also selects `aws-lc-rs` at :267, whereas landed decision [544] selects `rustcrypto`. Its combined dependency check must use the actual chosen features.

### F4 · fault · self-contradiction — A backup is configured to delete objects it cannot delete

`phase-07-plan.md:421–425`; `delivery.md` [new-12]

The SeaweedFS backup process is given `-doDeleteFiles` while its destination credential is prohibited from deleting files.

SeaweedFS 4.55's [`weed/command/filer_backup.go`](https://raw.githubusercontent.com/seaweedfs/seaweedfs/4.55/weed/command/filer_backup.go) explicitly defines that option as deleting destination files. It also distinguishes incremental retention and initial snapshot behavior. A continuously mirrored current tree is not, by itself, a historical restore point.

**Replacement:**

> A backup retains recoverable versions independently of the source's deletes. Its ongoing writer cannot remove retained restore points. The expiration procedure owns retention, and the restore trial uses an empty destination and the backup alone.

Test creation, replacement, deletion, interruption, and recovery of a previous object version, not merely successful copying.

The same scheduling boundary must coordinate pgBackRest backup, verification, expiration, and copying to additional targets. Copying a changing repository is not proof that its copy is independently restorable.

### F5 · fault · naive-scope — Five retained images cannot guarantee rollback

`phase-07-plan.md:373–375,407,625`; [new-4]; `delivery.md` [new-9]

A release's images may exist only on its machines and in a registry belonging to the deploying computer. The last five releases are therefore references to artifacts whose survival is contingent on those machines.

Consider a CI deployment followed by loss of the machine running the sole replica. A replacement runner has the release record but neither the previous daemon's image store nor the previous runner's registry. The documented rollback without rebuilding fails.

There is also no platform dimension in the release's image identity. An arm64 image built on one machine cannot be assumed runnable on an amd64 machine.

Docker's [multi-platform model](https://docs.docker.com/build/building/multi-platform/) distinguishes a platform-specific manifest from an index containing multiple manifests.

**Replacement for [new-4]:**

> A release identifies each process image by its immutable registry manifest and platform. Every retained release remains retrievable independently of the machines and runner that built it. Daemon-local image IDs are observed state, not release identity.

Use the tunnel as a transport where appropriate, not as the only durable artifact store. This also removes the need for two consumer-visible image identity paradigms.

### F6 · fault · missing-join — The release has no recoverable transition

`phase-07-plan.md:403–408,582`

The proposed sequence saves the release outcome, but does not specify what survives an interruption after a migration succeeds or after the first machine switches.

Each `once` operation is particularly problematic. A successful external effect followed by loss of its outcome record cannot safely be retried merely because the release is incomplete.

**Replacement:**

> An environment release records each transition durably before and after execution. It continues from observed state after interruption. A `once` operation with an indeterminate outcome is reported explicitly rather than assumed successful or rerun without its declared retry semantics.

Test a three-machine rollout interrupted during the second switch and a release task whose outcome cannot be determined. The current single successful load test cannot establish either behavior.

### F7 · fault · coupling — The network address space has an unstated limit and owner

`phase-07-plan.md:334,574`; `growth.md:153–163`

The fixed `/16`, divided into `/24` subnets, supplies **256 machine subnets and 253 container addresses per machine** after deducting the network, broadcast, and gateway addresses.

The allocator's scope is unspecified while environments and backends may share an account network. Separate allocators can produce identical routes; a single allocator exhausts the fixed range.

Tailscale's [subnet routing documentation](https://tailscale.com/docs/features/subnet-routers) explains that identical advertised prefixes can be treated as alternate routes to the same destination, not separate address namespaces.

**Replacement:**

> The network owns allocation across all its participating environments and backends. Placement accounts for address capacity and existing allocations. The engine preserves allocation identity during machine replacement and refuses an exhausted or overlapping allocation.

The boot dependency is also contradictory: growth:162 places the network unit after Docker starts but before Docker starts its automatically restarted containers. [Docker's restart policies](https://docs.docker.com/engine/containers/start-containers-automatically/) cannot be assumed to wait for that separate unit.

Trial [19] must prove the complete startup dependency, not just connectivity after both services have settled.

### F8 · fault · coupling — Memory division ignores placement's other reservations

`phase-07-plan.md:382,627`; [new-5]; `growth.md:132`

Dividing machine RAM by the number of stateful instances ignores explicit limits, app replicas, telemetry, host services, and transient deployment demand.

A deterministic counterexample:

| Allocation              | MiB   |
| :---------------------- | :---- |
| Machine                 | 2,048 |
| Explicit stateful limit | 768   |
| Implicit share          | 1,024 |
| Other workloads         | 512   |
| Total committed         | 2,304 |

PostgreSQL additionally allocates `work_mem` per applicable operation, potentially multiple times per query and across concurrent sessions. This is explicit in the [PostgreSQL 19 resource settings reference](https://www.postgresql.org/docs/19/runtime-config-resource.html).

**Replacement for [new-5]:**

> Placement assigns each instance an effective memory budget from the machine's allocatable capacity and other reservations. The planner derives PostgreSQL settings from that budget and the instance's connection and maintenance bounds. Those settings enter the configuration hash.

The move from startup computation to planning stands. The denominator does not.

The related PostgreSQL sharing decision must also state its remaining coupling. `queue-model.md:198,206` establishes that separate databases still share disk, WAL availability, and instance recovery. A database per app is not an independent failure domain.

### F9 · fault · wrong-fact — DNS route generation fails on mixed machine origins

`phase-07-plan.md:390–395`; S12

The plan creates A/AAAA records for rented machines and a CNAME for an owned machine addressed by hostname, all under the same route.

Cloudflare [explicitly refuses this combination](https://developers.cloudflare.com/dns/manage-dns-records/troubleshooting/records-with-same-name/). It also refuses a second CNAME at that name.

The smallest counterexample is one rented machine and one owned machine serving replicas of the same process.

**Replacement:**

> The proxy form derives the route's DNS records from the complete origin set. SSH connection names are not assumed to be public traffic addresses. An origin set uses one DNS-compatible representation and has a defined reachability and failover contract.

DNS-only round-robin must not be described as health-aware edge failover. `growth.md:198` already records that its failure handling belongs to the client.

Certificate issuance can remain centralized, but S12 cannot finish while the renewal mechanism at :395 is unnamed and undecided.

### F10 · fault · wrong-fact — The native BuildKit route has narrower proof than [new-3] claims

`phase-07-plan.md:228,364,455,623`; [new-3]

The remote proof was `ListWorkers`, not a build. `plan-07-ssh.md:44` records 761 response bytes and 0.159 s. The actual solve ran against the local daemon, with a `tonic` channel.

The proposed implementation instead uses `tonic` code generation over the existing `hyper` transport, and its newest target is a later Docker/BuildKit release.

BuildKit v0.35.1's [`exporter/containerimage/export.go`](https://raw.githubusercontent.com/moby/buildkit/v0.35.1/exporter/containerimage/export.go) supports registry pushing and image-store export, but that does not establish the exact Moby exporter behavior that [new-4] additionally assumes.

**Replacement for [new-3]:**

> Native BuildKit gRPC is the selected candidate for the single build route. Open row [120] closes when the engine's selected transport completes a solve on the pinned daemon, over both local and machine connections, and exports the required immutable image artifact.

Retain the candidate. Do not substitute a successful RPC connectivity test for the missing end-to-end build.

### F11 · tooling · wrong-fact — Dependency waiting has no demonstrated resolution

`phase-07-plan.md:93–95,103,341,588–590`; S1 and S7

Neither `age` nor `gix` passes the recorded dependency policy.

The proposed future `dashmap` improvement is contradicted by `plan-07-crates.md:57`: version 7.0.0-rc2 depends on `hashbrown` 0.15.2, merely replacing one incompatible version with another.

For snapshots, the already-used Git program is the strongest alternative. The archived experiment establishes `git add` against a copied index as the oracle, including preservation of the user's real index. Adding `gix` solely to reproduce this behavior is not yet demonstrated to reduce the system.

For encryption, waiting for an unspecified release is not a construction plan. Evaluate the pinned upstream command-line helper under ARCH section 03 rather than writing a new encryption implementation.

Both choices require complete equivalence and dependency checks before adoption.

### F12 · fault · missing-join — Section 07 is not an executable dependency graph

`phase-07-plan.md:533–592`

The refreshed graph omits dependencies that its own tables require:

- S3 reads S2's credentials, but the new graph omits that edge.
- S9 requires a registry endpoint for the same-solve export promised by [new-4], while S10 follows S9.
- S13 requires S11 and the release record's store, but the graph omits these direct dependencies.
- S6 still contains an obsolete SFTP copy instruction at :330, against [new-9].
- S14 waits for pgschema supporting PostgreSQL 19, while its proposed resolution is an untested source modification.
- S17 promises `pg_upgrade --swap`; the reported 7.5-second trial at :474 used `--link`. That trial establishes neither the selected operation nor its recovery properties.

Split registry availability from artifact publication, derive the graph from one slice-dependency table, and keep incompatible or unavailable prerequisites visibly blocked.

## 2. Hold against all ten companies

| Company            | Failure exposed                                                                                           |
| :----------------- | :-------------------------------------------------------------------------------------------------------- |
| Marketplace        | Concurrent deployments and payment release tasks require F1 and F6.                                       |
| Tenant SaaS        | Regional environments require account-wide network allocation and explicit recovery jurisdictions.        |
| AI product         | Native builds and GPU-bearing machines require platform and capacity-aware placement.                     |
| Ledger             | Recoverable state, independently retained backups, and coordinated release tasks are indispensable.       |
| Device fleet       | DNS-only edge failover is inadequate for long-lived connections; machine identity is not device identity. |
| Media pipeline     | Platform-specific worker images and large retained datasets expose artifact and backup assumptions.       |
| Analytics product  | Shared database disk and WAL remain common failure domains.                                               |
| Mobile backend     | Rollback must survive machine replacement, not merely process replacement.                                |
| Shop               | Overlapping releases and shared workers require coordinated tasks and release outcomes.                   |
| Developer platform | The subnet and durable-artifact limits surface when adding cells, machines, and regions.                  |

**Worked trace:** The portfolio backend can use R2, one machine, a generated Dockerfile, CoreDNS, and Traefik without changing its app declaration. Adding its second machine exposes the registry dependency. Replacing its first machine exposes the missing durable image location.

A ledger backend makes the same assumption fail more severely: replacing a failed machine requires both a retrievable release image and a proven independent data restore point. Neither the tunnel nor a continuously mirrored object tree supplies that guarantee alone.

No additional consumer-facing word is required to repair those internal joins.

## 3. Disposition of drafted decisions

| Decision | Disposition                                                                                                                                    |
| :------- | :--------------------------------------------------------------------------------------------------------------------------------------------- |
| [new-1]  | Replace with F1; include actual bucket trial results.                                                                                          |
| [new-2]  | Stands. Local unencrypted records need no otherwise-unused root key.                                                                           |
| [new-3]  | Retain as candidate, not a closed trial.                                                                                                       |
| [new-4]  | Replace with durable, platform-qualified artifact identity.                                                                                    |
| [new-5]  | Retain planner ownership; replace memory derivation.                                                                                           |
| [new-6]  | Retain `key_data()` comparison. Specify how the initial read-only plan handles a machine whose key is not yet recorded.                        |
| [new-7]  | Retain Debian 13 as the rented-machine choice; owned-machine capability and reachability requirements still need their complete trial.         |
| [new-8]  | Retain kernel networking for machines; explicitly preserve a reachable deployment path for private owned machines and private CI environments. |
| [new-9]  | Retain atomic file replacement. Include interrupted and concurrent file publication cases in S3's trial.                                       |

## 4. Evidence and verification

Fresh read-only checks produced:

```text
/16: 256 /24 subnets
Container addresses per subnet: 253
Dependency interleaving consistent: False
Modeled memory allocation exceeds capacity: 256 MiB
```

I independently inspected the pinned `rusty-s3` signing implementation and `ssh-key` public key structure. The latter confirms that equality includes the comment, affirming [new-6].

The supplied bucket trial recorded two passing vendor cases in **20.701 seconds**, with R2 passing all conditional-create races and B2 refusing them. These are supplied results, not freshly executed trials.

No files were changed, and no images, guests, or vendor resources were created. The sandbox is read-only. The report therefore appears here in full rather than at the scratch path. Breaks before and after are inapplicable to this draft-only review.

### Spec and ledger corrections

- DESIGN [455], ARCH:135 and :142 — replace the mutation and persistence boundary as above.
- BRIEF [48], DESIGN [41] — durable registry manifest identity survives machine replacement.
- DESIGN [63], ARCH:80 — planner computes memory settings from effective allocated resources.
- DESIGN [464], [544]; STANDARD [24], [44] — distinguish supported presigned object operations from unsettled bucket operations.
- STANDARD [120], [165], [169], [182], [193], [194], [198] — remain open wherever the corresponding end-to-end behavior is absent. No implementation row closes from this review.

At this BASE, BRIEF:116 already names Lima, and SHAPE:124 is a **backup** declaration, not the B2 state-store declaration the draft identifies. Remove those stale contradiction claims.

### Unverified

- Remote state recovery — interrupt trial [05] during provider creation, then reconcile from a separate runner.
- Image identity and transport — run S9/S10 on Docker 29.10.1 over the selected transport, with clean peer stores and differing architectures.
- Network allocation and boot order — run trial [19] with two environments sharing one network and restart each machine.
- Backup independence — run trial [21], plus SeaweedFS historical restoration after source deletion.
- Release interruption — extend `release_under_load` to interruption and recovery across multiple machines.
- Exact newest-release dependency combination — repeat the combined deny check using the actually selected features.
- Remaining archived vendor trials, certificate renewal, pgschema compatibility, and the complete source survey were not independently rerun. Their documented results remain provisional where they are the only evidence.

