# Deployment state

`zirbana-state` persists environment records and claims in local files or S3-compatible object storage. Records retain service assignments, generated values, native resource identities and deployment history across controller runs.

## Use in a Rust project

Add `zirbana-state` to the Cargo dependencies and use the nightly Rust toolchain selected in the repository. Choose an `environment::EnvironmentStore` and use `read` for a snapshot. Create a bucket store with `bucket::Store::from_client` and a configured `aws_sdk_s3::Client`. When changing an environment, use `open` to hold its claim through an `environment::EnvironmentLock`. Writes accept the snapshot issued by that claim. Compare the observed plan basis with the state read under the claim before executing it.

Use `EnvironmentLock::begin_release` to record a release identity and its intent in one write. Use `intend` before sending an individual operation to its external system. The returned request identity is stable across controller runs. Record native progress with `receive`. Use `complete` to publish a terminal receipt and its applied outcome in one write, or `finish` when its evidence is already durable. When the outcome is unknown, open the same intent and use its native evidence to recover. Call `release` to settle a pending state write and return the claim.

`EnvironmentStore::inspect` reports the current record, committed revisions and any holder visible to the store. `revision` opens a committed snapshot. Bucket writes require an object store that implements request preconditions. State claims serialize state publication. A mutation that can outlive its caller still needs its native condition or a durable provider request identity.

`bucket::Store::import_legacy` explicitly transfers a unit's former bucket layout while holding its original claim. It copies the committed history before publishing the new state record and retains the original objects. Point remaining controllers at the new layout before resuming operations.
