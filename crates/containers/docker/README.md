# Docker operation

`zirbana-docker` observes and converges containers for one Docker Engine over a Unix socket, a managed Linux guest or an SSH connection. It exposes native Engine data alongside typed project ownership and change decisions.

## Use in a Rust project

Add `zirbana-docker` to the Cargo dependencies and use the nightly Rust toolchain selected in the repository. Pass a Docker socket to `endpoint::reached` or an open SSH connection to `endpoint::dialed`. The connection also exposes Bollard operations for logs, exec and inspection.

Call `endpoint::observe_daemon` for runtime facts and `rollout::observe_project` for a specific project. Pass that observation and the desired containers to `rollout::planned`. Inspect the resulting `rollout::Steps` before applying changes with `rollout::changed`.

Readiness belongs to a particular container. If replacements have started, call `group::recover_groups` before reusing the project observations. Retain the project's identity when opening the same deployment from another controller.
