# [SSH]

`zirbana-ssh` runs commands, opens subsystems and forwards streams over SSH, without the program `ssh`. It checks the key of the host before it signs in.

Programs need nightly Rust and a Tokio runtime with I/O and time enabled. `zirbana_ssh::keys` has the types for keys, certificates and agent identities.

## [01]-[ONE_COMMAND]

This function reads the kernel release of a host that is in your `known_hosts` file.

```rust
#![feature(default_field_values)]

use core::error::Error;
use core::num::NonZero;
use std::path::Path;

use secrecy::SecretString;
use zirbana_ssh::authentication::private_key;
use zirbana_ssh::host_keys::HostKeys;
use zirbana_ssh::{Client, ClientConfig};

async fn kernel(home: &Path) -> Result<String, Box<dyn Error>> {
    let key = private_key(&SecretString::from(std::fs::read_to_string(home.join(".ssh/id_ed25519"))?), None)?;
    let known = HostKeys::read([home.join(".ssh/known_hosts")], "box.example".into(), const { NonZero::new(22).unwrap() }).await?;
    let config = ClientConfig { host: "box.example".into(), user: "deploy".into(), auth: key.into(), trust: known, .. };
    let client = Client::open(config).await?;
    let printed = client.exec(["uname", "-r"], tokio::io::empty()).await?;
    client.disconnect().await;
    Ok(String::from_utf8(printed)?)
}
```

`timeout` limits connection and login together, and is 30 seconds for each host on the way. After 15 seconds of silence, set in `keepalive`, the client sends a probe. It ends the connection after 3 `unanswered` ones. With `None` for `keepalive`, a call to a host that vanished can wait for hours, or without end through a jump host.

## [02]-[HOST_KEYS]

`ClientConfig::trust` holds the `HostKeys` that decide over the key a host presents:

| [INDEX] | [FIELD]       | [MEANS]                                                                                 |
| :-----: | :------------ | :-------------------------------------------------------------------------------------- |
|  [01]   | `keys`        | Accept these keys                                                                       |
|  [02]   | `authorities` | Accept valid certificates for this host name that one of these keys issued              |
|  [03]   | `revoked`     | Refuse these keys and the certificates they issued, whatever the other fields say       |
|  [04]   | `accept_new`  | Accept any key while there is neither a key nor an authority, and from then on it alone |
|  [05]   | `unreadable`  | Line of `known_hosts` that can speak of this host and says nothing we can read          |

`HostKeys::from(key)` accepts that key alone. `HostKeys::read` returns what files of OpenSSH hold for a host and port. Missing files count as empty, and nothing writes to them. An unreadable revocation is an error. Another unreadable line forbids `accept_new`, as it can hold the key of the host, and is the source of the `SshError::HostKey` that follows. Correct or remove it.

```rust
let trust = HostKeys { accept_new: true, ..HostKeys::read(files, host, port).await? };
```

With `accept_new`, nothing protects the first connection. Later connections of its `Client` or `Pool` require the key it presented. The package stores no key, so save `host_key` and list it under `keys` on the next run. On a port other than 22, a key in `known_hosts` counts only when it is recorded as `[host]:port`. Authorities and revocations count without the port too.

After `SshError::HostKey`, compare the presented fingerprint with the host over another way before you list the new key.

## [03]-[AUTHORIZED_KEYS]

`AuthorizedKeys` edits the content of an `authorized_keys` file. Reading the file from the host and putting it back is up to you. A `Grant` is one line that lets a key sign in, with its options and comment.

```rust
use zirbana_ssh::authorized_keys::AuthorizedKeys;
use zirbana_ssh::keys::PublicKey;

fn succeed(content: Vec<u8>, key: &PublicKey, successor: &PublicKey) -> Vec<u8> {
    let file = AuthorizedKeys::from(content);
    file.with(successor, file.grants(key)).into()
}
```

`with` adds the lines a key lacks, so a repeat changes nothing. `without` removes the lines of a key. Comments and `cert-authority` lines grant no login to the key they name, and stay.

## [04]-[CONNECTION]

`Auth` signs in with a key, with an OpenSSH certificate and its key, or with an identity of an SSH agent. `authentication::generate_key` makes a new key. `Auth::certificate` reads the certificate from its OpenSSH text. `Auth::agent` takes the one identity an agent holds, or the one of a stated public key, and prefers a certificate of that key. Passwords, one-time codes and the file `~/.ssh/config` are not supported.

`Client` is one connection and knows the way back to its host. `config` returns what opened it, and trusts the key the host presented. `config().auth.public_key()` is the login key, also behind a certificate or after the identities of the agent changed.

- `Client::connect_stream` signs in over a stream you opened, such as the output of another program, and ignores `jump`
- `current` and `reconnect` of such a client dial `host`, through `jump` where you state one
- `Client::open` tries the next address of a host name after 250 ms, or at once when one fails, and uses the first that connects
- `ClientConfig::prefer` takes algorithms of one `AlgorithmKind` by name, in order of preference. No names keep the defaults
- `Preferred::POST_QUANTUM` in `ClientConfig::preferred` allows post-quantum key exchanges alone
- `max_sessions` is 10, and further commands wait. State `MaxSessions` of the server when it is lower
- `Connect failed` for a session is what OpenSSH answers when `MaxSessions` is reached
- After a command ends, its slot is free once the host answers a probe, as OpenSSH has released the session by then
- Without an answer, the slot is free again after `timeout` and five more seconds

| [INDEX] | [METHOD]    | [OPENS]                                                                                        |
| :-----: | :---------- | :--------------------------------------------------------------------------------------------- |
|  [01]   | `current`   | Nothing while this connection is open, and otherwise one successor for all who ask             |
|  [02]   | `reconnect` | Successor of this connection, for a lost one or a login that has to notice a new group         |
|  [03]   | `hold`      | Command that stays, such as `journalctl --follow`, on a second connection when no slot is free |

They leave the connection they are called on open, and require the host key it presented. `current` and `reconnect` go to the address at which this host was opened last, through the present connection of its jump host.

To try another login beside this one, change its configuration:

```rust
let other = Client::open(ClientConfig { auth, ..client.config().clone() }).await?;
```

State a `Client` as `ClientConfig::jump` to reach a host through another one. `Client::open` goes through its present connection, and opens it again when it is lost.

`wait_for_login` repeats an attempt until the host accepts it, for a server that boots or has yet to take a new key. The caller names the errors that pass with time. The limit also cuts an attempt under way, and the last refusal is returned.

```rust
let is_early = |error: &SshError| error.is_retryable() || error.is_login_refused();
let client = wait_for_login(Duration::from_mins(10), || Client::open(config.clone()), is_early).await?;
```

Connections stay open until their last `Client`, process, forward and stream is dropped.

### [04.1]-[MANY_HOSTS]

Programs that manage many hosts open them through a `Pool`, under a key of their own. Whoever opens a key while a connection of it is open shares that one.

```rust
use std::sync::Arc;

use zirbana_ssh::{Client, ClientConfig, Pool, SshError};

async fn behind(pool: &Pool<&'static str>, bastion: ClientConfig, web: ClientConfig) -> Result<Client, Arc<SshError>> {
    let destination = async {
        let jump = pool.open("bastion", async { Ok::<_, Arc<SshError>>(bastion) }).await?;
        Ok(ClientConfig { jump: Some(jump), ..web })
    };
    pool.open("web", destination).await
}
```

- `open` runs the future, which says how to reach the host, only when no connection answers. It can ask a cloud provider for the address
- Put into the key what the connection has to match: the login and the host keys you trust. Another key has a connection of its own
- `open` compares neither, so a caller with stricter trust gets the connection that is open under its key
- Connections are shared once they answer a probe within a second, or within the time their login took
- Silent ones stay with those who use them, and a new one takes their place in the pool
- Calls that wait for the same opening share its failure. The next call tries again
- When the call that opens a host is dropped, one that waits beside it opens the host in its place
- With `accept_new`, the first key a host presents is required under its key in the pool, also at another address. Give a replaced host another key
- `Pool::disconnect` ends all connections of the pool, those behind a jump host first
- Work that goes on after its caller has left, such as the end of an upload, holds a `Client::background_task` until it is done
- `Pool::disconnect` waits for all background tasks without a limit, also when the work moved on to a new connection

## [05]-[COMMANDS]

- `run` returns stdout, stderr and status. `exec` returns stdout and requires status zero
- `process` and `subsystem` return a [`Process`](../terminal/README.md#03-run_with_pipes) with open streams
- `attach` joins the local terminal to a login shell or a command, and returns `SIGPIPE` when the reader of its output left

Commands are lists of words, quoted for POSIX shells and `fish`, so start `sh -c` for a pipeline. `run` and `exec` hold stdout whole in memory and shorten stderr in the middle.

Commands have no time limit of their own, and calls wait while all `max_sessions` are in use. Bound a call where you need it, for example with `tokio::time::timeout`.

When you drop a call on an open connection, the client tries to send `TERM` to the running command and waits up to five seconds for it to exit. Commands can keep running if they ignore the signal or the server fails to deliver it. OpenSSH before 7.9 does not deliver it. Await `disconnect` before your program exits. Each connection’s `timeout` limits the wait for cleanup. Dropping the `disconnect` future ends the wait early.

## [06]-[LOST_CONNECTION]

When the connection breaks, the command on the host runs on until it ends by itself or fails to write its output. Nothing is repeated by itself.

Every further call on that connection fails with `SshError::Disconnected`, whose source says why it ended.

After `SshError::NoExitStatus` with the reason `NoExitStatus::Missing`, the command can have run in part, to its end, or still run. `is_retryable` is true for this error too. It says that a new connection can help, and not that a repeat is safe. Call `current`, look at what the command changed, and only then repeat it.

## [07]-[FORWARDS]

- `direct` opens one stream to a TCP address or a Unix socket that the host reaches. After you drop it, what you wrote is still delivered
- `listen` listens on the host at a TCP address or Unix socket
- `Listener::accept` returns each connection as a stream, and `Listener::forward` connects them to an address or socket that this computer reaches
- When one end of a forwarded connection closes, the other end reads what was sent and then the end of the stream. Its next write fails

Dropping a `Forward` or `Listener` starts closing its listener, and a `Forward` closes its connections. Await `close` for the answer of the host, which may refuse to give up the address. Losing the SSH connection completes `Forward::ended`. Open new forwards after `reconnect`.

For a port here that leads to the host, use `Machine::forward` of [`zirbana-machine`](../machine/README.md#03-commands). It opens a `direct` stream for each caller, over the present connection of the host.

On OpenSSH, only the login user and `root` can connect to a forwarded socket, unless `StreamLocalBindMask` admits others. Released versions leave its file behind and refuse a path that exists. `close` does not delete the file, as another program can have taken the path. Delete it before you forward there again, or set `StreamLocalBindUnlink yes` on the server.
