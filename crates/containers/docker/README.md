# Docker Engine

`zirbana-docker` observes and reconciles containers, networks and volumes on one Docker Engine. Use the workspace's nightly Rust toolchain.

## Connect and observe

Pass a Unix socket or a managed Lima socket to `Docker::connect` with its `Reach` variant. Use `endpoint::dialed` with an open SSH connection. Bollard methods remain available for native Engine operations.

`endpoint::observe_daemon` supplies platform, image store and gateway information alongside native system and version responses. `rollout::observe_project` reads the project's containers, image evidence, networks and volumes.

## Plan and apply

Pass desired containers and observed state to `rollout::planned`. Each replacement includes the drift that requires it. `Steps::apply` accepts image acquisition and change functions and orders application, port release and network cleanup. `Docker::ensure_network` accepts native network settings, including IPAM and driver options. `Docker::ensure_volume` and `Docker::retire_volume` account for volume ownership and attachment.

Call `replacement::recover_project` before observing a project with interrupted replacements. A staged handover keeps its predecessor for the traffic owner. Call `replacement::complete_handover` after switching traffic or `replacement::rollback_handover` to restore the retained predecessor after a failed switch.

## Operate a container

Use `Docker::capture` for bounded command output and optional input. `Docker::attach_exec` opens interactive streams, and `Docker::exit_status` reads the process outcome after those streams close. `Docker::wait_exit` reads a container task's exit and `Docker::tail_logs` limits diagnostic output.

Use `Docker::put_files` to populate stopped or minimal containers. `Docker::replace_file` stages a regular file and uses `mv` in a running container for atomic replacement. `Docker::read_file` reads a bounded regular file. The archive upload and download methods stream a whole Docker archive.
