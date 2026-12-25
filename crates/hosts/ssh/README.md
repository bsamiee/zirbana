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
    let trusted = HostKeyPolicy::known_hosts([home.join(".ssh/known_hosts")], "box.example".into(), port, HostKeyPolicy::Known(Vec::new())).await?;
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

| [INDEX] | [POLICY]                              | [ACCEPTS]                                                               |
| :-----: | :------------------------------------ | :---------------------------------------------------------------------- |
|  [01]   | `HostKeyPolicy::Known`                | Listed keys. An empty list refuses every host                           |
|  [02]   | `HostKeyPolicy::CertificateAuthority` | Valid host certificates that a listed key issued for this host name     |
|  [03]   | `HostKeyPolicy::AcceptNew`            | Any key                                                                 |
|  [04]   | `HostKeyPolicy::Revoked`              | What the policy inside accepts, except listed keys and what they issued |

Hosts with another key are refused before the login. `SshError::HostKey` holds the fingerprint it presented and those expected. Compare the first with the host over another way, then list the new key. Nothing accepts it for you. When the host has no key of a listed kind any more, the error is `SshError::Transport`. Revoked keys and invalid certificates give `SshError::HostIdentity`.

`AcceptNew` checks nothing on the first connection, and the package stores nothing. Save `Client::host_key` and use `Known` in the next run, otherwise a changed key goes unnoticed. Within one run, `Client::reconnect` accepts only the key it saw first.

`HostKeyPolicy::known_hosts` reads files of OpenSSH with plain, hashed and wildcard names, `@cert-authority` and `@revoked`. It never writes them. For a host they do not name, it returns the policy in its last argument.

- For a port other than 22 it looks for `[host]:port` alone. `ssh` also accepts an entry without the port
- Authorities count only for a host without a key of its own
- Missing files count as empty. An unreadable line is skipped with a warning through `tracing`, also when it is `@revoked`

## [02]-[CONNECTION]

`Auth` signs in with a key, with an OpenSSH certificate and its key, or with one identity of an SSH agent. `private_key` decodes a key and takes the passphrase of an encrypted one. Passwords and one-time codes are not supported. When the server wants one after the key, `SshError::Login` has `partial: true`.

| [INDEX] | [SETTING]      | [DEFAULT] | [EFFECT]                                                                  |
| :-----: | :------------- | :-------- | :------------------------------------------------------------------------ |
|  [01]   | `timeout`      | None      | Limits connection, host check and login together, and bounds `disconnect` |
|  [02]   | `keepalive`    | None      | Ends the connection after that many unanswered probes                     |
|  [03]   | `max_sessions` | 10        | Further commands wait here. Set it to `MaxSessions` of the server         |
|  [04]   | `jump`         | None      | Connects through another `Client`, which is opened again if it has ended  |

State `timeout` and `keepalive`. Without them, a call to a host that vanished waits until the operating system gives up, which can take hours, and through a jump host without end.

`Client::open_stream` uses a stream you provide. `reconnect` cannot open that again and returns `SshError::CallerStream`.

## [03]-[COMMANDS]

- `run` returns stdout, stderr and status. `exec` returns stdout and requires status zero. Both send their input from any `AsyncRead`
- `process` and `subsystem` return a [`Process`](../terminal/README.md#03-run_with_pipes) with open streams
- `attach` joins the local terminal to a login shell or a command

Commands are lists of words, quoted for POSIX shells and `fish`, so start `sh -c` for a pipeline. Words with a NUL byte are refused, and a login shell of the C family cannot take a line break. `run` and `exec` hold stdout whole in memory and keep the first and last 512 KiB of stderr.

Dropping a call sends `TERM` to its command, closes its input and closes the session after at most 5 seconds. Commands that ignore `TERM` run on. OpenSSH delivers the signal from release 7.9.

## [04]-[LOST_CONNECTION]

No signal reaches the host when the connection breaks. OpenSSH ends the input of a command, and the command runs on until it ends by itself or fails to write its output. Nothing reconnects or repeats by itself. All calls and forwards of the client fail or end.

| [INDEX] | [FAILURE]                                                    | [COMMAND]                                       |
| :-----: | :----------------------------------------------------------- | :---------------------------------------------- |
|  [01]   | `SshError` from `Client::open`                               | Was not sent                                    |
|  [02]   | `SshError::Command`                                          | Ran and ended with the status in the error      |
|  [03]   | `SshError::NoExitStatus` with reason `NoExitStatus::Refused` | Was refused by the server                       |
|  [04]   | `SshError::NoExitStatus` with reason `NoExitStatus::Missing` | Can have run in part, to its end, or still runs |

`is_retryable` is true for the last row as well. It says that a new connection can help, and not that a repeat is safe. Call `reconnect`, look at what the command changed, and only then repeat it. `is_transport_loss` tells whether the connection was lost.

## [05]-[FORWARDS]

`direct` opens one stream to a TCP address or a Unix socket that the host reaches. `forward_local` listens here and connects there. `forward_remote` listens on the host and connects here. Without a target it holds the port and refuses connections. Port 0 lets the listening side choose, and `Forward::port` returns the choice.

Keep the `Forward` for as long as you need it. Dropping it ends the listener and its connections, and `close` also returns whether the host released the port. Forwards end with their connection, so open them again on the new client. When a single connection through a forward fails, only `tracing` reports it.
