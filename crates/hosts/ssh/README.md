# [SSH]

`zirbana-ssh` runs commands, opens subsystems and forwards streams over SSH, without the program `ssh`. It checks the key of the host before it signs in.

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

Programs that use it need nightly Rust and a Tokio runtime with I/O and time enabled. Keys, certificates and agent identities are types of `russh`, so depend on the version this package uses.

## [01]-[HOST_KEYS]

`HostKeyPolicy` lists what you know of the host. Its default refuses every host, and each field accepts or refuses more:

| [INDEX] | [FIELD]       | [EFFECT]                                                                      |
| :-----: | :------------ | :---------------------------------------------------------------------------- |
|  [01]   | `keys`        | Accepts these keys                                                            |
|  [02]   | `authorities` | Accepts a valid host certificate for this host name that one of them issued   |
|  [03]   | `revoked`     | Refuses these keys, and certificates they issued, whatever else accepts them  |
|  [04]   | `accepts_new` | Accepts any key that is not revoked while `keys` and `authorities` are empty  |

Hosts are refused before the login. With `keys`, `SshError::HostKey` holds the fingerprint the host presented and those expected. Compare the first with the host over another way, then list the new key. Nothing accepts it for you. Without `keys`, or for a revoked key, the error is `SshError::HostIdentity`.

`accepts_new` checks nothing on the first connection, and the package stores nothing. Save `Client::host_key` and state it in `keys` for the next run, otherwise a changed key goes unnoticed. Within one run, `Client::reconnect` accepts only the key it saw first.

`HostKeyPolicy::with_known_hosts` adds what files of OpenSSH hold for the host, with hashed and wildcard names, `@cert-authority` and `@revoked`. It never writes them.

- For a port other than 22, `[host]:port` counts before an entry without a port
- With `accepts_new`, a key recorded without the port is ignored, and the first key that port presents is accepted
- Missing files count as empty. A line about the host that cannot be read is an error if it can revoke a key, or if no key or authority of the host is known without it. `SshError::KnownHostsLine` names it. Other such lines are skipped with a warning through `tracing`
- An unknown marker counts as an unreadable `@revoked`, and a line whose hosts cannot be read is about every host

## [02]-[CONNECTION]

`Auth` signs in with a key, with an OpenSSH certificate and its key, or with one of the identities `agent_identities` lists from an SSH agent. `private_key` decodes a key and takes the passphrase of an encrypted one. Passwords and one-time codes are not supported. When the server wants one after the key, `SshError::Login` has `partial: true`.

| [INDEX] | [SETTING]      | [DEFAULT] | [EFFECT]                                                                                       |
| :-----: | :------------- | :-------- | :--------------------------------------------------------------------------------------------- |
|  [01]   | `timeout`      | None      | Limits connection, host check and login together, through every jump host. Bounds `disconnect` |
|  [02]   | `keepalive`    | None      | Ends the connection after that many unanswered probes, or a write blocked as long              |
|  [03]   | `max_sessions` | 10        | Further commands wait here. State `MaxSessions` of the server when it is lower                 |
|  [04]   | `jump`         | None      | Connects through another `Client`, which is opened again if it has ended                       |

State `timeout` and `keepalive`. Without them, a call to a host that vanished waits until the operating system gives up, which can take hours, and through a jump host without end.

After the first command, a client holds one session open ahead of the next while the limit allows it. It counts toward `MaxSessions` like a running command.

Start a command that stays, such as `journalctl --follow`, with `hold`. It leaves one session of the limit free for further commands, and opens a connection of its own when there is none to spare.

Connections stay open until their last `Client`, process, forward and stream is dropped. `Client::open_stream` uses a stream you provide. `reconnect` cannot open that again and returns `SshError::CallerStream`.

## [03]-[COMMANDS]

- `run` returns stdout, stderr and status. `exec` returns stdout and requires status zero. Both send their input from any `AsyncRead`
- `process` and `subsystem` return a [`Process`](../terminal/README.md#03-run_with_pipes) with open streams
- `attach` joins the local terminal to a login shell or a command

Commands are lists of words, quoted for POSIX shells and `fish`, so start `sh -c` for a pipeline. Words with a NUL byte are refused, and a login shell of the C family cannot take a line break. `run` and `exec` hold stdout whole in memory and keep the first and last 512 KiB of stderr.

Dropping a call sends `TERM` to its command, closes its input and closes the session after at most 5 seconds. `disconnect` waits for that. Commands that ignore `TERM` run on. OpenSSH delivers the signal from release 7.9.

## [04]-[LOST_CONNECTION]

No signal reaches the host when the connection breaks. OpenSSH ends the input of a command, and the command runs on until it ends by itself or fails to write its output. Nothing is repeated by itself.

| [INDEX] | [FAILURE]                                                    | [COMMAND]                                       |
| :-----: | :----------------------------------------------------------- | :---------------------------------------------- |
|  [01]   | `SshError` from `Client::open`                               | Was not sent                                    |
|  [02]   | `SshError::Command`                                          | Ran and ended with the status in the error      |
|  [03]   | `SshError::NoExitStatus` with reason `NoExitStatus::Refused` | Was refused by the server                       |
|  [04]   | `SshError::NoExitStatus` with reason `NoExitStatus::Missing` | Can have run in part, to its end, or still runs |

Commands that ended while part of their output was still on its way are in the last row too, so output that was cut is never returned as a success.

`is_retryable` is true for that row as well. It says that a new connection can help, and not that a repeat is safe. Call `reconnect`, look at what the command changed, and only then repeat it. `is_transport_loss` tells whether the connection was lost.

## [05]-[FORWARDS]

`direct` opens one stream to a TCP address or a Unix socket that the host reaches. `forward_local` listens here and connects there. `forward_remote` listens on the host and connects to a host name, address or Unix socket that this computer reaches. Without a target it holds the port and refuses connections. Port 0 lets the listening side choose, and `Forward::port` returns the choice.

Keep the `Forward` for as long as you need it. Dropping it ends the listener and its connections, and `close` also returns whether the host released the port. Forwards end with their connection, which completes `Forward::ended`. Open them again on the new client. When a single connection through a forward fails, only `tracing` reports it.
