# [RELEASES]

Changes become operations with a target, cause, dependencies, data effect, interruption and cost. One graph describes named releases, previews and promotion, and is the target for local apply, rollback and removal.

Available deployment operations and current request shapes are in the [CLI](../../cli/README.md), [deployment](../../crates/infrastructure/deployment/README.md) and [state](../../crates/infrastructure/state/README.md) packages. Delivery supports GitHub. [Named apply](../../crates/infrastructure/deployment/README.md#01-named_apply) runs one graph of changes. Local apply and removal through that graph, weighted and blue-green rollout, artifact promotion and other code hosts define the target.

## [01]-[PLANS]

Saved plans hold the graph itself. Each change states its address, action, reason, settings, dependencies, interruption, effect on data and cost. Settings include the digest of an image, a [captured source](builds.md#02-capture), a schema or a host program, with its platform, arguments and supervisor scope. Secret values enter as keyed digests, so a rotated secret shows as a changed setting. They also hold the definition, the engine and a fingerprint of the state at each address.

Apply builds the graph again from live observations and compares it address by address. It performs the listed changes alone, continues those an earlier attempt began and refuses anything else with the address that changed. Repeating a completed plan verifies that its containers keep their IDs and remain running.

Planning chosen apps places them beside the workloads that already run. Their processes, routes, services and data come with them. Shared parents and required machines are read and stay as they are, except for a firewall port the chosen routes need. Failed observations of unrelated addresses do not hold the change back. When a team declares a rule for cost, retention or residency, inventory evaluates the live objects and the plan evaluates the proposed result, including retained objects. A missing price leaves a budget comparison unknown. An unpriced resource never counts as free.

- Selections name the consumers they affect. A planned removal of chosen apps refuses to strand a retained consumer
- Report unreadable suppliers or hosts as unknown. Dependent work waits and independent results remain available
- Record completed effects before releasing dependents. Failures report both completed and unresolved work
- Report costs remaining after removal, including retained data, outstanding orders and reserved capacity

## [02]-[STATE]

Address records hold native identity, owner, dependencies, effective fields and protection. Each record also holds its open request with intent, native receipt and result. Releases name the addresses they cover and keep the values of those addresses. Each claim appends to its own log, and a conditional write to one head per environment opens, merges and closes the logs. Checkpoints keep every value and release until a caller removes it.

| [INDEX] | [STORE]              | [CONDITIONAL_UPDATE]                |
| :-----: | :------------------- | :---------------------------------- |
|  [01]   | Local files          | File lock and atomic replacement    |
|  [02]   | S3-compatible bucket | Conditional request on current ETag |
|  [03]   | Google Cloud Storage | Generation precondition             |
|  [04]   | Azure Blob Storage   | Conditional request on current ETag |
|  [05]   | PostgreSQL           | Transaction under current revision  |

Stores support create-if-absent and compare-and-swap. The first claim on an environment proves that its store refuses a stale write. File state belongs to one computer. Remote state credentials come from outside the store. Records and saved plans are sealed to named readers, each with their own key. [`state share`](../../cli/README.md#01-state) replaces them. Moving state stops new claims, copies the current records, closes the origin and then opens the destination. [`state move`](../../cli/README.md#01-state) does so for each environment of the backend.

## [03]-[CLAIMS_AND_RECOVERY]

Claims protect changed addresses exclusively and their dependencies against incompatible changes. One conditional write claims every address of a change. A shared server is read by each run that uses it, and written by one that gives it a new database, sender or extension. A holder renews its claim while it runs. The store's clock decides when an abandoned claim gives way, and a takeover closes the log of the previous holder, so its next write is refused. A holder reads the head after each write, so a program that slept past a takeover learns of it before acting on the write. A controller stops dispatching when the claim is lost. Agents reject a stale generation. Provider operations use native preconditions where supported. Outstanding requests remain unresolved across generations until their receipts or the provider's repeat guarantees settle them.

| [INDEX] | [INTERRUPTION]        | [RECOVERY_EVIDENCE]                          |
| :-----: | :-------------------- | :------------------------------------------- |
|  [01]   | Create or change      | Provider receipt, token, owner and native ID |
|  [02]   | Container replacement | Candidate, predecessor and serving routes    |
|  [03]   | Schema reconciliation | Live catalog and committed SQL groups        |
|  [04]   | Task completion       | Attempt, output and exit before disposal     |
|  [05]   | Traffic shift         | Loaded route revisions and drain progress    |

Named apply commits each app by itself. Apps that did not finish return to their previous version before the run ends, and the next apply continues with what is missing. Subsequent applies recover open effects before submitting incompatible operations. They keep effect identities and report unresolved evidence. Manual state recovery records the outcome with its original request identity. If the current record is missing but native assets or history exist, recover recorded ownership or adopt the assets before creating resources.

## [04]-[ROLLOUT]

1. Resolve one artifact per platform or use the digests of an accepted release
2. Apply schema additions compatible with running and retained releases
3. Run release tasks and record their outcomes
4. Start candidates, observe readiness and shift traffic by the selected strategy
5. Observe release health, finish the shift and drain predecessors
6. Retain the predecessor's artifact, configuration and rollback compatibility until its retention ends

| [INDEX] | [STRATEGY] | [TRANSITION]                                     |
| :-----: | :--------- | :----------------------------------------------- |
|  [01]   | Rolling    | Replace a batch while preserving ready capacity  |
|  [02]   | Weighted   | Advance shares after each observation window     |
|  [03]   | Blue-green | Switch together after the candidate set is ready |
|  [04]   | Recreate   | Stop the old set before bringing up the new one  |

Required ports, writable volumes and devices can prevent concurrent versions. The plan states the interruption and refuses an incompatible strategy. Weighted rollout uses the selected ingress or compute supplier's traffic controls and reports the behavior for existing connections, sessions and clients with no cookie. Failures return traffic to a compatible predecessor. Inconclusive measurements hold at the currently applied share. Destructive schema operations wait until no running or retained release requires the removed objects.

## [05]-[ROLLBACK_AND_PROMOTION]

Rollback selects a recorded compatible release and plans the same workload and traffic operations without rebuilding. It leaves committed database writes and external effects in place. Superseded task outcomes remain visible. If an older release requires removed objects, incompatible credentials or data a later release already transformed, the plan names the incompatibility. Restoring data uses the [restore contract](backup-and-movement.md).

Promotion reuses an accepted artifact set and resolves the destination's settings and service bindings. A build that embeds destination values cannot be promoted as the same artifact. Environment order follows the source ref and release ancestry. An explicit rollback or promotion provides a new desired release. A delayed event cannot replace it merely by arriving later.

## [06]-[DELIVERY]

GitHub, GitLab and Forgejo adapters read source refs, changes and release events, publish deployment outcomes and write the pipeline from the project's declaration. Each runner uses a pinned engine. The identity is scoped to the repository and environment, with federation where supplied. Plans and runtime credentials stay out of runs from untrusted forks. Controllers can apply a saved plan from a separate runner with the same project basis.

Previews use isolated data, credentials and routes and capture outgoing communications locally. Creation accounts for quotas and resources needed by production. Closure or expiration drains routes and retires compute. Any intentionally retained data remains listed under its preview owner.

## [07]-[DRIFT_AND_REMOVAL]

Drift compares declared, last applied and observed values by owned field. A definition edit and an external mutation produce different reasons. An unreadable observation remains unknown. The same reconciliation can run from a client or an unattended controller. Import and adoption use the [provider contract](providers.md).

Removal resolves from recorded dependencies, verifies ownership and drains consumers before stopping suppliers. Protection is recorded and cleared by a distinct applied change. Retained volumes, archives, buckets and prepaid commitments have their own policy and disposition. Deleting retained data requires the target to be named separately.
