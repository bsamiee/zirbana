# [STATE]

`zirbana-state` keeps any serializable value for each environment of a project, with its releases and a journal of requests, in local files or an S3-compatible bucket. One claim writes at a time, and a program that stops midway finds what it had sent.

```rust
use std::path::PathBuf;

use zirbana::names::Name;
use zirbana_state::environment::{ClaimStore, Holder};
use zirbana_state::errors::StateFailure;

async fn count_deployment(folder: PathBuf, project: Name, environment: &Name, holder: &Holder) -> Result<u64, StateFailure> {
    let store = ClaimStore::File { store: folder, backend: project };
    let mut claim = store.open::<u64>(environment, holder).await?;
    let deployments = claim
        .update(|state| {
            state.contents += 1;
            Ok::<_, StateFailure>(state.contents)
        })
        .await?;
    claim.release().await?;
    Ok(deployments)
}
```

- `ClaimStore::read` reads without a claim
- `Snapshot::basis` identifies the complete snapshot. `Claim::require_basis` refuses a plan if the snapshot changed
- `Claim::update` writes every change of its closure together, and the claim shows them once they are stored
- `Claim::reconcile` reads the stored state after a write with a lost reply
- `Claim::intend` records a request before it is sent and returns the same request ID when it is sent again
- `Operation::sequence` gives the order in which requests were recorded across revisions
- `Claim::receive` keeps the provider's receipt, and `Claim::complete` ends the request
- `ClaimStore::inspect` lists revisions and the holder, and `revision` reads a retained one
- `environment::Exposed` writes the secrets of a value, which `secrecy` leaves out

File claims end with the process holding them. Bucket claims use conditional writes and stay after a crash. Call `bucket::Store::unlock` once the holder stops.

Bucket claims finish a staged archive before writing new state. Each revision has one archive object.

Bucket records are sealed with age. `StateKey` takes an identity or a file of identities. The first identity seals records and each identity can open them. Put a new identity first and call `Claim::rekey` to seal state and its history again.
