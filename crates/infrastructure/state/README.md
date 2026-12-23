# Deployment state

`zirbana-state` persists resource ownership, issued credentials, port assignments, and operation history in local files or S3-compatible storage.

## Environment claims

Open an `environment::ClaimStore` with a directory or a configured `bucket::Store`. Use `read` for planning and `open` to acquire a claim. `Claim::state` borrows the confirmed snapshot. Compare a plan's basis with `require_basis` after opening the claim and before sending mutations.

Use `Claim::update` to publish related changes together. Draft changes become visible through the claim after publication succeeds. When an interrupted write leaves the result uncertain, `reconcile` reads stored state and returns its basis. Claims belong to one environment. File claims read the stored record before each change and expire when the holding file descriptor closes. Bucket claims use conditional requests and require the previous controller to stop before an operator unlocks them.

Record an operation with `intend` before sending its native request. The journal returns the same request identity when the operation resumes. Use `receive` to record native progress and `complete` to publish a receipt and the applied outcome together. Release publication preserves a revision snapshot. `inspect` reports revisions and the visible holder. `revision` reads a committed snapshot. Call `release` when finished with the claim.

## Bucket records

`bucket::Store::from_client` borrows an `aws_sdk_s3::Client` for an endpoint that honors conditional writes. `StateKey` accepts an age identity or an identity file. The first identity seals new records and every supplied identity can open existing records. Place a replacement identity first during rotation and keep earlier identities available for historical snapshots. `Lock::rekey` re-encrypts the current state and credentials under a claim.

`Store::import_legacy` imports the former bucket layout while holding its original claim. Import copies committed history and retains the source objects. Switch controllers to the imported layout before resuming operations.
