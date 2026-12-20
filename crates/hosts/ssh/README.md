# SSH connections and channels

`zirbana-ssh` runs commands, transfers files and forwards streams over SSH. It reports operation failures with host and protocol evidence.

## Connect

Build a `connection::Connect` with a host, port, user, `Auth` and `HostTrust`. Decode an encrypted or unencrypted key with `connection::private_key`, use an OpenSSH client certificate, or choose an identity from an SSH agent. Use `HostTrust::Pinned` for a known key or `HostTrust::Authority` for a host certificate issued by a trusted CA. `HostTrust::FirstUse` learns the first key. Save `Connection::host_key` to carry that identity across runs.

Set `Connect::jump` to reach a host through another SSH connection. A jump resolves the destination from the remote side. `Connection::open_stream` accepts a caller-provided async transport. `Connect` also accepts an opening timeout, protocol keepalive policy and a session limit. Reconnect dials the network route again or requires a new caller-provided stream.

## Run and transfer

- Use `Connection::run` for separate stdout, stderr and numeric status. `Connection::exec` requires status zero and returns stdout. Both accept binary input and optional root execution.
- Use `Connection::process` for streaming commands. Drive stdin and output together for bidirectional workloads. `Process::next_output` preserves separate stdout and stderr chunks. `wait` returns the numeric exit code and `wait_success` requires zero. Both close stdin and consume remaining output.
- Use `Process::checked_eof` when a byte-stream protocol should surface command failure through its read result. The process retains a bounded stderr tail for diagnostics. `Connection::subsystem` opens a native subsystem such as SFTP.
- `Connection::read_file` preserves missing files as an optional result. `write_file` and `write_stream` stage content beside its destination, apply its mode and publish after receiving the declared length. Set `file::WriteOptions::create_new` to publish only at an unused path.
- The default `terminal` feature supplies `Connection::attach` for an interactive shell or command on a caller-provided console. It returns the local process exit code. Use `run` or `process` for the native numeric status and signal evidence.

## Forward

`Connection::direct` opens a stream to a TCP endpoint or Unix socket reachable from the SSH host. A TCP target can carry an address or remote hostname. `forward_local` listens on a local socket and opens a direct channel for each peer. `forward_remote` requests an SSH-side TCP listener and optionally forwards traffic to a local TCP socket. A remote listener without a destination reserves its port.

Keep the `forward::Forward` while its consumers use the listener. Await `Forward::close` to finish relay shutdown and observe the listener release result.
