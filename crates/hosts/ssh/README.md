# [SSH]

`zirbana-ssh` runs commands, opens subsystems and forwards streams over SSH, without the program `ssh`. It checks the key of the host before it signs in.

Programs need nightly Rust and a Tokio runtime with I/O and time enabled. Keys, certificates and agent identities are types of `russh`, so depend on the version this package uses.

## [01]-[ONE_COMMAND]

This function reads the kernel release of a host that is in your `known_hosts` file.

```rust
use core::error::Error;
use core::num::NonZero;
use core::time::Duration;
use std::path::Path;
use std::sync::Arc;

use secrecy::SecretString;
use zirbana_ssh::authentication::{Auth, private_key};
use zirbana_ssh::host_keys::HostKeyPolicy;
use zirbana_ssh::{Client, ClientConfig};

async fn kernel(home: &Path) -> Result<String, Box<dyn Error>> {
    let port = const { NonZero::new(22).unwrap() };
    let key = private_key(&SecretString::from(std::fs::read_to_string(home.join(".ssh/id_ed25519"))?), None)?;
    let trusted = HostKeyPolicy::default().with_known_hosts([home.join(".ssh/known_hosts")], "box.example".into(), port).await?;
    let stated = ClientConfig::new("box.example".into(), port, "deploy".into(), Auth::Key(Arc::new(key)), trusted);
    let probes = (Duration::from_secs(15), const { NonZero::new(3).unwrap() });
    let client = Client::open(ClientConfig { timeout: Some(Duration::from_secs(15)), keepalive: Some(probes), ..stated }).await?;
    let printed = client.exec(["uname", "-r"], tokio::io::empty()).await?;
    client.disconnect().await;
    Ok(String::from_utf8(printed)?)
}
```

State `timeout` and `keepalive`, as here. Both are off by default, and a call to a host that vanished can then wait for hours, or without end through a jump host. `timeout` limits connection and login. `keepalive` ends the connection after that many unanswered probes.

## [02]-[HOST_KEYS]

`HostKeyPolicy` lists what you know of the host. Its default refuses every host, and each field accepts or refuses more:

| [INDEX] | [FIELD]       | [EFFECT]                                                                     |
| :-----: | :------------ | :--------------------------------------------------------------------------- |
|  [01]   | `keys`        | Accepts these keys                                                           |
|  [02]   | `authorities` | Accepts a valid certificate for this host name that one of them issued       |
|  [03]   | `revoked`     | Refuses these keys, and certificates they issued, whatever else accepts them |
|  [04]   | `accepts_new` | Accepts any key that is not revoked while `keys` and `authorities` are empty |

`with_known_hosts` adds what files of OpenSSH hold for the host, and never writes them. Missing files count as empty.

With `accepts_new`, nothing protects the first connection, and the package stores no key. Save `Client::host_key` and state it in `keys` for the next run, or a changed key goes unnoticed. On a port other than 22, a key in `known_hosts` counts only when it is recorded as `[host]:port`. Authorities and revocations count without the port too.

After `SshError::HostKey`, compare the presented fingerprint with the host over another way before you list the new key.

## [03]-[CONNECTION]

`Auth` signs in with a key, with an OpenSSH certificate and its key, or with an identity of an SSH agent. Passwords, one-time codes and the file `~/.ssh/config` are not supported.

`Client::auth` borrows the `Auth` value that opened the connection. Use `client.auth().public_key()` to get the login key, including the key behind a certificate, even if the agent's identities have since changed.

- `open` tries the next address of a host name after 250 ms, or at once when one fails, and uses the first that connects
- `jump` connects through another `Client`
- `authenticate` opens a separate connection with a new login identity and keeps the current connection open
- After `open_stream`, supply a fresh stream to `open_stream` for a new login. Both `reconnect` and `authenticate` return `SshError::CallerStream`
- `max_sessions` is 10, and further commands wait. State `MaxSessions` of the server when it is lower
- After a channel closes, the client waits for a reply to `ping` before reusing its slot so OpenSSH can release the session
- `hold` starts a command that stays, such as `journalctl --follow`, on another connection when no second session is free

Connections stay open until their last `Client`, process, forward and stream is dropped.

## [04]-[COMMANDS]

- `run` returns stdout, stderr and status. `exec` returns stdout and requires status zero
- `process` and `subsystem` return a [`Process`](../terminal/README.md#03-run_with_pipes) with open streams
- `attach` joins the local terminal to a login shell or a command, and returns `SIGPIPE` when the reader of its output left

Commands are lists of words, quoted for POSIX shells and `fish`, so start `sh -c` for a pipeline. `run` and `exec` hold stdout whole in memory and shorten stderr in the middle.

When you drop a call on an open connection, the client tries to send `TERM` to the running command and waits up to five seconds for it to exit. Commands can keep running if they ignore the signal or the server fails to deliver it. OpenSSH before 7.9 does not deliver it. Await `disconnect` before your program exits. Each connection’s `timeout` limits the wait for cleanup. Dropping the `disconnect` future ends the wait early. Set `group` to the same `ConnectionGroup` on all clients to disconnect them together, including connections opened by `reconnect`, `hold` and `jump`.

## [05]-[LOST_CONNECTION]

When the connection breaks, the command on the host runs on until it ends by itself or fails to write its output. Nothing is repeated by itself.

After `SshError::NoExitStatus` with the reason `NoExitStatus::Missing`, the command can have run in part, to its end, or still run. `is_retryable` is true for this error too. It says that a new connection can help, and not that a repeat is safe. Call `reconnect`, look at what the command changed, and only then repeat it.

## [06]-[FORWARDS]

- `direct` opens one stream to a TCP address or a Unix socket that the host reaches
- `forward_local` listens here and connects there
- `forward_remote` listens on the host at a TCP address or Unix socket, and connects to one that this computer reaches

Dropping a `Forward` starts closing its listener and connections. Await `Forward::close` to wait for relays and receive any error from canceling a remote listener. Losing the SSH connection completes `Forward::ended`. Open new forwards after `reconnect`.

On OpenSSH, only the login user and `root` can connect to a forwarded socket, unless `StreamLocalBindMask` admits others. Released versions leave its file behind and refuse a path that exists. `close` does not delete the file, as another program can have taken the path. Delete it before you forward there again, or set `StreamLocalBindUnlink yes` on the server.
