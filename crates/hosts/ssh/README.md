# [SSH]

`zirbana-ssh` runs commands, opens subsystems and forwards streams over SSH. Failures name the host, the command and what the server answered.

```rust
use zirbana_ssh::authentication::Auth;
use zirbana_ssh::host_keys::HostKeyPolicy;
use zirbana_ssh::{Client, ClientConfig, SshError};

async fn kernel(auth: Auth) -> Result<Vec<u8>, SshError> {
    let port = const { core::num::NonZero::new(22).unwrap() };
    let client = Client::open(ClientConfig::new("box.example".into(), port, "deploy".into(), auth, HostKeyPolicy { accepts_new: true, ..HostKeyPolicy::default() })).await?;
    client.exec(["uname", "-r"], tokio::io::empty()).await
}
```

## [01]-[CONNECT]

`ClientConfig` holds the host, port, user, `Auth` and `HostKeyPolicy`, and optionally a jump host, an opening timeout, keepalive and a limit of open sessions, ten by default as in OpenSSH. `Auth` takes a key, an OpenSSH certificate or an identity of an SSH agent. `authentication::private_key` decodes encrypted and plain keys.

`HostKeyPolicy` holds what is known of a host: its `keys`, the `authorities` whose host certificates it may present, and the `revoked` keys that are refused in either role. With `accepts_new`, a host without a known key is accepted with the first one it presents, and held to it from then on. Save `Client::host_key` to keep that identity across runs.

`HostKeyPolicy::with_known_hosts` adds what an operator already trusts from the `known_hosts` files of OpenSSH, by its rules: plain, hashed and wildcard names, their ports, and lines marked `@cert-authority` or `@revoked`. A line it cannot read is skipped.

`Client::open_stream` connects over a stream the caller provides. `Client::reconnect` dials the same route again. The opening timeout covers the whole chain of a jump host, and an error names the hop that did not answer. Clients behind one jump host that was lost share its next connection. `Client::disconnect` says goodbye and cuts a connection that does not end within the opening timeout.

With `keepalive`, a connection ends when the host answers none of the stated number of probes, or when the network takes no more data for as long. Without it, a connection to a host that vanished can wait without end. A connection lives as long as its last `Client`, process, forward or stream.

## [02]-[RUN]

- `Client::run` returns stdout, stderr and status. `Client::exec` requires status zero and returns stdout. Both read their input from any `AsyncRead`
- `Client::process` and `Client::subsystem` return a [`zirbana-terminal`](../terminal/README.md) `Process`, whose streams stay open while it runs. `Client::hold` does the same for a command that runs as long as its caller keeps it. When it would take the last session of the limit, it opens a connection of its own, so other commands never wait for it
- `Client::attach` joins a local console to a shell or command

`Client::process` starts a command with one message and sends input without waiting for the server's answer. The words are quoted for POSIX shells and `fish`. A login shell of the C family cannot take a word that holds a line break.

## [03]-[FORWARD]

`Client::direct` opens a stream to a TCP address or Unix socket the host reaches. `forward_local` listens here and connects there. `forward_remote` listens on the host and connects to a target here, by host name, address or Unix socket. Without a target it reserves the port. Keep the `Forward` while its listener is used. `Forward::ended` completes when its connection is lost, and `Forward::close` tells whether the listener was released.
