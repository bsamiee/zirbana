# [SSH]

`zirbana-ssh` runs commands, opens subsystems and forwards streams over SSH. Failures name the host, the command and what the server answered.

```rust
use zirbana_ssh::authentication::Auth;
use zirbana_ssh::host_keys::HostKeyPolicy;
use zirbana_ssh::{Client, ClientConfig, SshError};

async fn kernel(auth: Auth) -> Result<Vec<u8>, SshError> {
    let port = const { core::num::NonZero::new(22).unwrap() };
    let client = Client::open(ClientConfig::new("box.example".into(), port, "deploy".into(), auth, HostKeyPolicy::AcceptNew)).await?;
    client.exec(["uname", "-r"], tokio::io::empty()).await
}
```

## [01]-[CONNECT]

`ClientConfig` holds the host, port, user, `Auth` and `HostKeyPolicy`, and optionally a jump host, an opening timeout, keepalive and a limit of open sessions, ten by default as in OpenSSH. `Auth` takes a key, an OpenSSH certificate or an identity of an SSH agent. `authentication::private_key` decodes encrypted and plain keys.

`HostKeyPolicy::Known` accepts the keys it lists, `CertificateAuthority` accepts host certificates its keys issued, and `AcceptNew` accepts the first key seen. `Revoked` refuses the keys it lists, also as an authority, and leaves the rest to the policy it holds. Save `Client::host_key` to keep that identity across runs.

`HostKeyPolicy::known_hosts` reads the keys an operator already trusts from the `known_hosts` files of OpenSSH, and returns the policy you give it for a host they do not name. It matches names as OpenSSH does: plain, hashed or with wildcards, and with their port. Lines marked `@cert-authority` name authorities for a host without a key of its own, and lines marked `@revoked` revoke. A line it cannot read is skipped.

`Client::open_stream` connects over a stream the caller provides. `Client::reconnect` dials the same route again. `Client::disconnect` says goodbye and cuts a connection that does not end within the opening timeout.

With `keepalive`, a connection ends when the host answers none of the stated number of probes, or when the network takes no more data for as long. Without it, a connection to a host that vanished can wait without end.

## [02]-[RUN]

- `Client::run` returns stdout, stderr and status. `Client::exec` requires status zero and returns stdout. Both read their input from any `AsyncRead`
- `Client::process` and `Client::subsystem` return a [`zirbana-terminal`](../terminal/README.md) `Process`, whose streams stay open while it runs
- `Client::attach` joins a local console to a shell or command

`Client::process` starts a command with one message and sends input without waiting for the server's answer. The words are quoted for POSIX shells and `fish`. A login shell of the C family cannot take a word that holds a line break.

## [03]-[FORWARD]

`Client::direct` opens a stream to a TCP address or Unix socket the host reaches. `forward_local` listens here and connects there. `forward_remote` listens on the host, and without a target it reserves the port. Keep the `Forward` while its listener is used and await `Forward::close` to learn whether it was released.
