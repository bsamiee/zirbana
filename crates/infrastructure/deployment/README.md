# Deployment operations

`zirbana-deployment` plans and applies a decoded backend declaration on the local system or on named machines. It composes image builds, placement, releases, application access, service operations and state.

## Plan and apply

Use the workspace nightly Rust toolchain. Compile the declaration with `zirbana::definition::Document::compile` or load it with `Project::from_json`. Pass the validated document from `project.document()` to each operation. Use `plan::Target::Local` for the controller or `plan::Target::Named` for a declared environment.

Set `host::Host` to the canonical path of the project root, which identifies its local resources, the user home, the engine executable and the controller's program search path. The engine path is used to start session and supervision commands. A `host::Run` tracks time from the start of the request. Call `bound` with the effective timeout and supply a cancellation token or install signal handling.

- `plan::inspect` observes the target and returns a report. Read `Plan::partial()` before treating it as a complete observation.
- `rollout::apply` reconciles a local or named target. When the caller needs to examine a named proposal first, use `plan::Proposal::prepare` and consume it with `Proposal::apply`.
- `access::connect` runs a command or opens an interactive connection. Use `access::connect_captured` for a caller that owns the input and output streams. `access::logs` reads the selected container's output.
- `metrics::collect` reports what each machine and container returned. A running container can still lack a usable sample.

## Recover from an interrupted operation

Keep the deployment record and the controller's project directory available for the next invocation. `DeploymentError::recovery` identifies a supported next action when the error contains sufficient evidence. Inspect the affected state unit before releasing a claim. A new controller must establish that the previous one has stopped making changes.
