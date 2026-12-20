# SSH connections and channels

`zirbana-ssh` opens SSH connections, runs commands, writes files and forwards streams. Operation errors preserve the connection or channel context.

## Use in a Rust project

Add `zirbana-ssh` to the Cargo dependencies and use the nightly Rust toolchain selected in the repository. Pass the host, port, user and login key to `Connection::open`. Supply the stored host key for a known machine. Use `Connection::authenticated` when you already hold a decoded key.

Pass an argument sequence and input bytes and a `Privilege` to `Connection::run` for separate output streams and termination status. Use `Connection::exec` when a nonzero remote status is an error. Use `Connection::write_file` with `Privilege::Login` or `Privilege::Root` to stage a file and replace its remote path. Call `Connection::shell` for an interactive shell or `Connection::direct_tcp` for a stream to an endpoint reachable from the remote host.

Use `Connection::forward` to listen on the remote machine and send traffic to a local socket address. Use `Connection::listen` to accept local connections to an endpoint reachable from the remote machine. Keep forwarding handles for the lifetime of their consumers. Call `close` on the handle when you need the result of releasing its listener.

Use `Connection::exec_stdio` for a command that speaks a byte-stream protocol. Drain the stream and await its completion receiver to observe the process result. Dropping the stream releases the SSH channel.
