# SSH client

`zirbana-ssh` runs commands, transfers files and forwards streams over SSH. Failures name the host, the command and what the server answered.

```rust
use std::path::Path;

use zirbana_ssh::authentication::Auth;
use zirbana_ssh::commands::Privilege;
use zirbana_ssh::files::WriteOptions;
use zirbana_ssh::host_keys::HostKeyPolicy;
use zirbana_ssh::{Client, ClientConfig, SshError};

async fn kernel(auth: Auth) -> Result<Vec<u8>, SshError> {
    let port = const { core::num::NonZero::new(22).unwrap() };
    let client = Client::open(ClientConfig::new("box.example".into(), port, "deploy".into(), auth, HostKeyPolicy::AcceptNew)).await?;
    client.write_file(Path::new("/etc/motd"), b"managed\n", WriteOptions { privilege: Privilege::Root, ..WriteOptions::default() }).await?;
    client.exec(["uname", "-r"], &[], Privilege::User).await
}
```

## Connect

`ClientConfig` holds the host, port, user, `Auth` and `HostKeyPolicy`, and optionally a jump host, an opening timeout, keepalive and a session limit. `Auth` takes a key, an OpenSSH certificate or an identity of an SSH agent. `authentication::private_key` decodes encrypted and plain keys.

`HostKeyPolicy::Known` accepts one key, `CertificateAuthority` accepts host certificates it issued, and `AcceptNew` accepts the first key seen. Save `Client::host_key` to keep that identity across runs.

`Client::open_stream` connects over a stream the caller provides. `Client::reconnect` dials the same route again.

## Run and transfer

- `Client::run` returns stdout, stderr and status. `Client::exec` requires status zero and returns stdout. Both accept input and run as the login user or root
- `Client::process` streams a command, and `Client::subsystem` opens one such as SFTP. Drive input and output together. `Process::fail_on_exit_status` reports a failed command through the read side
- `Client::read_file` returns `None` for a missing file. `write_file` and `write_stream` stage content beside its destination, set its mode and publish it whole. `WriteOptions::create_new` refuses an existing path
- `Client::attach` joins a local console to a shell or command under the default `terminal` feature

## Forward

`Client::direct` opens a stream to a TCP address or Unix socket the host reaches. `forward_local` listens here and connects there. `forward_remote` listens on the host, and without a target it reserves the port. Keep the `Forward` while its listener is used and await `Forward::close` to learn whether it was released.
