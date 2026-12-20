# Provider operations

`zirbana-vendors` uses native provider APIs for compute, networks, DNS, buckets and managed services. Native provider adapters interpret operation results and service restrictions.

## Use in a Rust project

Add `zirbana-vendors` to the Cargo dependencies and use the nightly Rust toolchain selected in the repository. Construct `Accounts` with the values available to the caller and whether native credential discovery is enabled. Use `Accounts::scope` to select a resource's account.

Call `capacity::observe` with a declared compute selection to read catalog, price and quota evidence. Use `Accounts::locate` with the compute selection and native ID to read an existing machine. `Accounts::instance` also requires the observed size to match the selection. Keep offer evidence separate from measured capacity on a reachable machine.

Use `Accounts::allocate` with a persisted allocation identity for explicit provisioning. Retain the native receipt with that identity. If the provider response is lost, use `Accounts::recover` before deciding whether to retry.

Use `network::Scope` and `network::Peering` for network operations. A pending outcome includes a receipt. Save the receipt before polling, then observe the resource to recover provider identity.

Use `database::ClusterSpec` for DigitalOcean PostgreSQL and Valkey clusters. Pass a persisted request ID to establish ownership. Use `ClusterSpec::pool` for a PostgreSQL transaction endpoint sized from the server's connection budget. Read credentials separately through `ClusterSpec::connection`.

Use `objects::Store` to observe bucket configuration, create and reconcile a native S3 bucket, and presign data requests. Keep application, state and recovery buckets separately selected.
