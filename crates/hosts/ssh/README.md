# [SSH]

`zirbana-ssh` runs commands, opens subsystems and forwards streams over SSH, without the program `ssh`. It checks the key of the host before it signs in.

Programs need nightly Rust and a Tokio runtime with I/O and time enabled. Keys, certificates and agent identities are types of `russh`, so depend on the version this package uses.

## [01]-[ONE_COMMAND]

This function reads the kernel release of a host that is in your `known_hosts` file.

```rust
#![feature(default_field_values)]

use core::error::Error;
use std::path::Path;

use secrecy::SecretString;
use zirbana_ssh::authentication::private_key;
use zirbana_ssh::{Client, ClientConfig};

async fn kernel(home: &Path) -> Result<String, Box<dyn Error>> {
    let key = private_key(&SecretString::from(std::fs::read_to_string(home.join(".ssh/id_ed25519"))?), None)?;
    let config = ClientConfig { host: "box.example".into(), user: "deploy".into(), auth: key.into(), known_hosts: vec![home.join(".ssh/known_hosts")], .. };
    let client = Client::open(config).await?;
    let printed = client.exec(["uname", "-r"], tokio::io::empty()).await?;
    client.disconnect().await;
    Ok(String::from_utf8(printed)?)
}
```

`timeout` limits connection and login together, and is 30 seconds. After 15 seconds of silence, set in `keepalive`, the client sends a probe. It ends the connection after 3 `unanswered` ones. With `None` for `keepalive`, a call to a host that vanished can wait for hours, or without end through a jump host.

## [02]-[HOST_KEYS]

`ClientConfig::known_hosts` names files of OpenSSH, which are read for the host and port on every connection and never written. Missing files count as empty. `ClientConfig::trust` says what decides over the key a host presents:

| [INDEX] | [TRUST]    | [ACCEPTS]                                                                                              |
| :-----: | :--------- | :----------------------------------------------------------------------------------------------------- |
|  [01]   | `Known`    | What the files hold. This is the default                                                               |
|  [02]   | `Unknown`  | What the files hold, and any key of a host they do not hold                                            |
|  [03]   | `Keys`     | Keys you list, and valid certificates for this host name that an authority you list issued             |
|  [04]   | `Recorded` | Key you saved from an earlier connection. Once the files revoke it, what they hold decides             |
|  [05]   | `Created`  | Any key, as for a server ordered just now. What the files hold for its address belongs to another host |

Keys that the files or `HostKeys::revoked` revoke are refused in every case, and so are certificates they issued. `HostKeys::read` returns what files hold for a host.

With `Unknown` and `Created`, nothing protects the first connection. Clients that `reconnect`, `authenticate` or `hold` opens from it require the key it presented. The package stores no key, so save `Client::host_key` and pass it as `Trust::Recorded` on the next run. On a port other than 22, a key in `known_hosts` counts only when it is recorded as `[host]:port`. Authorities and revocations count without the port too.

After `SshError::HostKey`, compare the presented fingerprint with the host over another way before you list the new key.

## [03]-[AUTHORIZED_KEYS]

`AuthorizedKeys` edits the content of an `authorized_keys` file. Reading the file from the host and putting it back is up to you. A `Grant` is one line that lets a key sign in, with its options and comment.

```rust
use russh::keys::PublicKey;
use zirbana_ssh::authorized_keys::AuthorizedKeys;

fn succeed(content: Vec<u8>, key: &PublicKey, successor: &PublicKey) -> Vec<u8> {
    let file = AuthorizedKeys::from(content);
    file.with(successor, file.grants(key)).into()
}
```

`with` adds the lines a key lacks, so a repeat changes nothing. `without` removes the lines of a key. Comments and `cert-authority` lines grant no login to the key they name, and stay.

## [04]-[CONNECTION]

`Auth` signs in with a key, with an OpenSSH certificate and its key, or with an identity of an SSH agent. `Auth::certificate` reads the certificate from its OpenSSH text. `Auth::agent` takes the one identity an agent holds, or the one of a stated public key, and prefers a certificate of that key. Passwords, one-time codes and the file `~/.ssh/config` are not supported.

`Client::auth` borrows the `Auth` value that opened the connection. Use `client.auth().public_key()` to get the login key, including the key behind a certificate, even if the agent's identities have since changed.

- `open` tries the next address of a host name after 250 ms, or at once when one fails, and uses the first that connects
- `jump` connects through another `Client`. When that one is closed, all who connect through it share one new connection to the jump host
- `ClientConfig::prefer` takes algorithms of one `AlgorithmKind` by name, in order of preference. No names keep the defaults
- `authenticate` opens a separate connection with a new login identity and keeps the current connection open
- After `open_stream`, supply a fresh stream to `open_stream` for a new login. Both `reconnect` and `authenticate` return `SshError::CallerStream`
- `max_sessions` is 10, and further commands wait. State `MaxSessions` of the server when it is lower
- After a channel closes, the client waits for a reply to a probe before reusing its slot so OpenSSH can release the session
- `hold` starts a command that stays, such as `journalctl --follow`, on another connection when no second session is free

`wait_for_login` repeats an attempt until the host accepts it, for a server that boots or has yet to take a new key. The caller names the errors that pass with time. The limit also cuts an attempt under way, and the last refusal is returned.

```rust
let is_early = |error: &SshError| error.is_retryable() || matches!(error, SshError::Login { partial: false, .. });
let client = wait_for_login(Duration::from_mins(10), || Client::open(config.clone()), is_early).await?;
```

Connections stay open until their last `Client`, process, forward and stream is dropped.

## [05]-[COMMANDS]

- `run` returns stdout, stderr and status. `exec` returns stdout and requires status zero
- `process` and `subsystem` return a [`Process`](../terminal/README.md#03-run_with_pipes) with open streams
- `attach` joins the local terminal to a login shell or a command, and returns `SIGPIPE` when the reader of its output left

Commands are lists of words, quoted for POSIX shells and `fish`, so start `sh -c` for a pipeline. `run` and `exec` hold stdout whole in memory and shorten stderr in the middle.

When you drop a call on an open connection, the client tries to send `TERM` to the running command and waits up to five seconds for it to exit. Commands can keep running if they ignore the signal or the server fails to deliver it. OpenSSH before 7.9 does not deliver it. Await `disconnect` before your program exits. Each connection’s `timeout` limits the wait for cleanup. Dropping the `disconnect` future ends the wait early. Open clients with `ConnectionGroup::open` in place of `Client::open` to disconnect all of them together, including the connections `reconnect`, `authenticate`, `hold` and a replaced `jump` add.

## [06]-[LOST_CONNECTION]

When the connection breaks, the command on the host runs on until it ends by itself or fails to write its output. Nothing is repeated by itself.

Every further call on that connection fails with `SshError::Disconnected`, whose source says why it ended.

After `SshError::NoExitStatus` with the reason `NoExitStatus::Missing`, the command can have run in part, to its end, or still run. `is_retryable` is true for this error too. It says that a new connection can help, and not that a repeat is safe. Call `reconnect`, look at what the command changed, and only then repeat it.

## [07]-[FORWARDS]

- `direct` opens one stream to a TCP address or a Unix socket that the host reaches. After you drop it, what you wrote is still delivered
- `forward_local` listens here and connects there
- `forward_remote` listens on the host at a TCP address or Unix socket, and connects to one that this computer reaches

Dropping a `Forward` starts closing its listener and connections. Await `Forward::close` to wait for relays and receive any error from canceling a remote listener. Losing the SSH connection completes `Forward::ended`. Open new forwards after `reconnect`.

On OpenSSH, only the login user and `root` can connect to a forwarded socket, unless `StreamLocalBindMask` admits others. Released versions leave its file behind and refuse a path that exists. `close` does not delete the file, as another program can have taken the path. Delete it before you forward there again, or set `StreamLocalBindUnlink yes` on the server.
