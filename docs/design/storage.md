# Storage and movement

An app's storage, deployment state and recovery copies serve different owners. A bucket chosen for uploads must never become the state store or the recovery destination by implication. A share belongs to one logical request. Give it its own credentials and limits, even on an explicitly shared server.

## Available service operations

| Service | Current behavior | Limit |
| --- | --- | --- |
| Valkey | Resolve cache and key-value requests to prefixes. Compare user ACLs, apply changes and persist successful edits even when a sibling fails. | A namespace is not independent memory, eviction policy or durability. |
| SeaweedFS | Reconcile buckets, policies, lifecycle and access identities. Observe policy and lifecycle separately. Establish replacement access before retiring a previous key. | A bucket policy cannot establish immutable retention or restore a deleted object. |
| Traefik | Supply routing for supported internal object storage endpoints. | Publicly reachable routes, DNS and certificates have their own lifecycle. |
| S3, R2, Spaces and compatible endpoints | Read supported bucket facts. Selected stores also support deployment state where conditional writes are available. | A listing says nothing about safe concurrent state writes. |
| RustFS | The catalog includes a member choice and image identity. | A deployable form still needs native administration, readiness, credentials, storage and recovery. |

A named bucket can be requested by multiple applications. Public access, expiration and locking must agree across owners. An omitted lifecycle, an inaccessible lifecycle and a confirmed empty lifecycle mean different things. A policy change can expire existing objects. Describe that consequence before applying it.

## Other stores to deliver

- Keep disposable cache and durable key-value storage separate. Express eviction, memory, persistence, snapshots, replication, key ownership, expiry and major-version compatibility. Restore durable data before exposing writers.
- Cover multipart upload, signed access, object versions, delete markers, storage classes, lifecycle, legal holds, retention, replication and recovery. Distinguish bucket configuration from object contents. Preserve the endpoint and client interface across a hosted move.
- Give analytical workloads a ClickHouse database, explicit ownership, table structure, ingestion, materialized results, quotas and consistent exports. Time-series workloads need timestamp semantics, ordering, retention, rollups and late-arrival behavior. A device stream must tolerate replay.
- Support text and vector search within the requested database where it meets the workload. Include language and ranking configuration, index versions, dimensionality, distance operators, filters, reindexing and recovery. Separate the cost of rebuilding a derived index from recovering its source.
- Retain embedded storage, durable local files, feature flags and change capture. Each needs a specific owner, consistency model, transfer method and policy for data after removal.

## Moving data

Identify the actual storage format, source release and destination capabilities. Estimate space for both sides, transfer time, catch-up capacity and the interval in which writes may pause. Establish a consistent copy or backup and a replay position. Move data, schema, identities and necessary metadata. Compare native evidence at the destination before cutting traffic over.

Name the last point at which the source can resume without losing later writes. After that point, reversal needs a reverse transfer or recovery from history. Preserve the source through the declared retention window. A volume attachment, a successful process start or an engine checkpoint is insufficient evidence that data moved. Current named deployment refuses an unsupported transfer and scheduled backup plan.
