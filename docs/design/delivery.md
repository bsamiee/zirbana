# State, deployment and recovery

## What the engine records

The declaration describes the requested deployment. State identifies native resources, values issued at creation and the last deployment recorded as applied. Observation supplies evidence about what exists now. A durable record must be tied to the right backend and environment.

A local file store uses file locking. A named deployment can also use a bucket with conditional writes, encrypted state and history. A compatible storage endpoint must honor the write preconditions. Permission to list the bucket or a successful unconditional request cannot establish that property. Keep the root identity available independently of the stored objects.

The current bucket layout stores the active record at `<backend>/<unit>/state`. When it is missing, the engine looks for other objects under that unit and its former history prefix. Finding an earlier `state.age`, `credentials.age`, lock or history entry stops initialization. This release has no automatic import. Keep the original objects and the engine that wrote them together until their ownership, credentials and history can be transferred.

An environment record holds server requests and IDs, SSH host identities, volume placements, service credentials, published ports and pending and applied deployment identities. A pending request describes an operation that might already have reached the provider. After an ambiguous response, discover the existing resource before attempting another creation. A record for an initialized cluster must survive a failed attempt to finish configuration.

## Where execution can stop

| Point of interruption | Existing evidence | How to proceed |
| --- | --- | --- |
| Before a server ID is recorded | Pending request and provider ownership identity | Discover the matching server. Do not repeat a purchase on the strength of a timeout. |
| During first boot | Server identity, address, SSH identity and initialization status | Resume on the same host. Refuse substitution. |
| During container replacement | Project identity, candidate and predecessor receipts, bindings and readiness | Recover the group before normal reconciliation. |
| After a database change | Live catalog, stored cluster identity, schema receipt and application data | Read the actual result. Restoring an older process cannot reverse committed SQL. |
| During a multi-machine deployment | Individual host results and pending deployment identity | Keep completed work and report failed targets. Do not claim a completed deployment while required work is missing. |

A run can lose the reply to a successful mutation. Read the result under the same ownership identity. A lock protecting a file or object cannot by itself prevent a stale controller from issuing a remote command. Manual unlock is appropriate only after the previous actor has stopped.

## Release contract to build

1. Save the basis of the plan, including the prior state revision, selected provider identities, source tree, platform images, schema and runtime settings. Re-read the basis after acquiring the claim. A stale plan needs a new decision.
2. Give each change a concrete target and dependency list. Distinguish creation, adoption, update, replacement, movement, retirement and intentional retention. Extend the current environment claim to independently owned account, machine and app changes where concurrency requires it. A delayed controller must lose the ability to publish or mutate after ownership transfers.
3. Journal intent before an external action, then the native receipt and observed result. Preserve creation-only outputs. Keep recoverable checkpoints and a way to import and repair state. Opening an older record must never initialize a fresh service over its data.
4. Build a release once per platform and promote that identity. Apply compatible schema changes before dependent workloads. Run release tasks once per release and initialization work once per new database. Stage candidates, shift traffic, drain established connections and keep a known recovery target. Identify data changes that close the rollback window.
5. Connect the code host to delivery without requiring a second infrastructure program. Own build identity, access, artifact retention, deployment events and logs. Give previews separate ownership and expiry. A scheduled comparison should explain changed resources, drift, unobserved evidence and cost. Keep release automation for Zirbana itself separate.
6. Complete explicit retirement with a dependency order and data disposition. Removing access, deleting a server, deleting a volume and cancelling billing have different effects. Keep history and recovery data through their agreed retention periods.
