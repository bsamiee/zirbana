# Provider operations

`zirbana-vendors` works with provider accounts to discover capacity, read compute instances, resolve DNS, inspect network resources and read hosted service catalogs. Native provider adapters interpret operation results and service restrictions.

## Use in a Rust project

Add `zirbana-vendors` to the Cargo dependencies and use the nightly Rust toolchain selected in the repository. Construct `Accounts` with the values available to the caller and whether native credential discovery is enabled. Use `Accounts::scope` to select a resource's account.

Call `capacity::observe` with a declared compute selection to read catalog, price and quota evidence. Use `Accounts::locate` with the compute selection and native ID to read an existing machine. `Accounts::instance` also requires the observed size to match the selection. Keep offer evidence separate from measured capacity on a reachable machine.

Use `Accounts::allocate` with a persisted allocation identity for explicit provisioning. Retain the native receipt with that identity. If the provider response is lost, use `Accounts::recover` before deciding whether to retry. Use the `dns`, `network`, `objects`, `doppler` and `postgres` modules for their respective resources.
