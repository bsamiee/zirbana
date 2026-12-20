# Deployment operations

`zirbana-deployment` plans and applies a decoded backend declaration on the local system or on named machines. It composes image builds, placement, releases, application access, service operations and state.

## Use in a Rust project

Add `zirbana-deployment` to the Cargo dependencies and use the nightly Rust toolchain selected in the repository. Supply a decoded `Document`, an environment `Target` and `Host` settings for the controller. Set `Host::engine` to the executable that provides engine-managed session and supervision commands. A `Run` owns the operation deadline and cancellation.

Start with `plan` to observe drift and obtain a `Plan` describing proposed changes. Call `apply` to reconcile a deployment. Set the working directory to the declaration's project when using operations that resolve project files. Use `connect` and `logs` when you need named access to deployed resources.
