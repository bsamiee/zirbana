//! The SSH driver, row 06 of `docs/ARCHITECTURE.md` section 02.2: one `russh` connection per machine.
//!
//! The connection carries a machine's commands, its files, Docker's API, and the remote forwards back to this computer (`docs/DESIGN.md`
//! section 07.2).
//!
//! A machine is reached at port 22 of its stated `host` as its `user`, `root` where none is stated (decision 186), within 30 seconds, since
//! `russh` sets no limit on a connect, and a keepalive every 15 seconds ends a connection whose peer missed three (gap 04.3 row 05 of
//! `docs/research/phase-07-plan.md`). Its host key is the one the store keeps, compared by key data, since `ssh_key::PublicKey` equality also
//! reads a comment, which a key read from a `.pub` file holds and the wire's never does (`ssh-key-0.7.0-rc.12/src/public.rs:94-107`).

use core::net::SocketAddr;
use core::time::Duration;
use core::{fmt, future};
use std::collections::BTreeMap;
use std::error::Report;
use std::sync::Arc;
use std::sync::nonpoison::Mutex;
use std::{io, panic};

use russh::client::{self, AuthResult, ChannelOpenHandle, Handle, Msg, Session};
use russh::keys::ssh_key::Fingerprint;
use russh::keys::{HashAlg, PrivateKey, PrivateKeyWithHashAlg, PublicKey, PublicKeyOrCertificate};
use russh::{Channel, ChannelMsg, ChannelStream, Sig};
use tokio::io::AsyncRead;
use tokio::net::TcpStream;
use tokio::task::JoinSet;
use tokio::time;
use zirbana_document::Ssh;

/// What a machine's SSH server refuses the engine, or fails at.
#[derive(Debug, thiserror::Error)]
pub enum MachineError {
    /// A host key other than the one the store keeps, which a changed machine or another one at its address presents (decision 186).
    #[error("`{host}` presented the host key {presented}, where the store keeps {kept}")]
    HostKey { host: String, kept: Box<Fingerprint>, presented: Box<Fingerprint> },
    #[error("`{host}` {step}")]
    Refused { host: String, step: Step },
    #[error("`{command}` on `{host}` {failed}")]
    Command { host: String, command: String, failed: Failed },
    /// A path or an owner holding a NUL, which no shell word holds.
    #[error(transparent)]
    Quote(#[from] shlex::QuoteError),
    #[error(transparent)]
    Ssh(#[from] russh::Error),
}

/// A step a machine's SSH server refused or never answered.
#[derive(Debug, thiserror::Error)]
pub enum Step {
    #[error("answered no SSH connection within {} seconds", CONNECT.as_secs())]
    Connect,
    #[error("refused `{user}` by the key the secret store holds for it")]
    Key { user: String },
    /// A remote forward of a loopback port, 0 for any, which OpenSSH's `AllowTcpForwarding no` refuses, as Alpine's own `sshd_config` sets it,
    /// and a port another connection holds.
    #[error("refused a remote forward of its loopback port {port}: its SSH server needs `AllowTcpForwarding yes`, and that port free")]
    Forward { port: u32 },
}

/// How a command on a machine failed.
#[derive(Debug, thiserror::Error)]
pub enum Failed {
    #[error("exited {status}: {err}")]
    Exited { status: u32, err: String },
    #[error("ended by the signal {signal:?}")]
    Signalled { signal: Sig },
    /// The server closed its channel with neither a status nor a signal.
    #[error("ended with no exit status")]
    Unended,
    #[error("was refused by the SSH server")]
    Unrun,
}

/// How long a connection may take to answer.
const CONNECT: Duration = Duration::from_secs(30);

/// One authenticated connection to a machine, cloned by each task that opens a channel on it, with the user it logged in as and the keys that
/// connect it again.
#[derive(Clone)]
pub struct Machine {
    pub(crate) host: Arc<str>,
    pub(crate) user: Arc<str>,
    key: Arc<PrivateKey>,
    kept: PublicKey,
    handle: Arc<Handle<Remote>>,
    forwards: Arc<Mutex<BTreeMap<u32, SocketAddr>>>,
}

/// A connection is its machine's host to a reader, since `russh` writes no `Debug` of its handle.
impl fmt::Debug for Machine {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result { f.debug_struct("Machine").field("host", &self.host).field("user", &self.user).finish_non_exhaustive() }
}

/// The machine's end of a connection: the host key it must present, and where each port it forwards back carries a connection to.
struct Remote {
    host: Arc<str>,
    kept: PublicKey,
    forwards: Arc<Mutex<BTreeMap<u32, SocketAddr>>>,
    /// The copy of each forwarded connection, aborted with the connection.
    relays: JoinSet<()>,
}

impl client::Handler for Remote {
    type Error = MachineError;

    fn check_server_key(&mut self, server_public_key: &PublicKeyOrCertificate) -> impl Future<Output = Result<bool, MachineError>> + Send {
        let presented = match server_public_key {
            PublicKeyOrCertificate::PublicKey { key, hash_alg: _ } => key.key_data(),
            PublicKeyOrCertificate::Certificate(certificate) => certificate.public_key(),
        };
        let refused = || MachineError::HostKey { host: self.host.to_string(), kept: Box::new(self.kept.fingerprint(HashAlg::Sha256)), presented: Box::new(presented.fingerprint(HashAlg::Sha256)) };
        future::ready((presented == self.kept.key_data()).ok_or_else(refused).map(|()| true))
    }

    /// Carries a connection the machine opened to a forwarded port to the local address that port forwards to, and rejects one to a port no
    /// forward of this connection bound by dropping its reply.
    async fn server_channel_open_forwarded_tcpip(
        &mut self,
        channel: Channel<Msg>,
        _connected_address: &str,
        connected_port: u32,
        _originator_address: &str,
        _originator_port: u32,
        reply: ChannelOpenHandle,
        _session: &mut Session,
    ) -> Result<(), MachineError> {
        let Some(local) = self.forwards.lock().get(&connected_port).copied() else { return Ok(()) };
        reply.accept().await;
        // A relay is aborted only with the set, so a failed join it holds is a panic.
        while let Some(joined) = self.relays.try_join_next() {
            if let Err(failed) = joined
                && failed.is_panic()
            {
                panic::resume_unwind(failed.into_panic());
            }
        }
        self.relays.spawn(async move {
            let relayed = async {
                let mut stream = TcpStream::connect(local).await?;
                tokio::io::copy_bidirectional(&mut channel.into_stream(), &mut stream).await.map(drop)
            };
            relayed.await.unwrap_or_else(|error: io::Error| tracing::warn!(%local, error = %Report::new(&error), "a forwarded connection ended in failure"));
        });
        Ok(())
    }
}

/// One connection to the machine `ssh` states, expecting `host_key`, authenticated by `key` (gap 04.3 row 04).
pub async fn connected(ssh: &Ssh, key: Arc<PrivateKey>, host_key: PublicKey) -> Result<Machine, MachineError> {
    connecting(ssh.host.as_ref().into(), ssh.user.as_deref().unwrap_or("root").into(), key, host_key).await
}

/// A new connection to the machine of `machine` as its user by its keys, which holds the groups that user holds now, as a login takes them
/// (`docs/DESIGN.md` section 07.1).
pub async fn again(machine: &Machine) -> Result<Machine, MachineError> { connecting(Arc::clone(&machine.host), Arc::clone(&machine.user), Arc::clone(&machine.key), machine.kept.clone()).await }

async fn connecting(host: Arc<str>, user: Arc<str>, key: Arc<PrivateKey>, kept: PublicKey) -> Result<Machine, MachineError> {
    let config = client::Config { keepalive_interval: Some(Duration::from_secs(15)), keepalive_max: 3, ..client::Config::default() };
    let forwards = Arc::<Mutex<BTreeMap<u32, SocketAddr>>>::default();
    let remote = Remote { host: Arc::clone(&host), kept: kept.clone(), forwards: Arc::clone(&forwards), relays: JoinSet::new() };
    let connecting = time::timeout(CONNECT, client::connect(Arc::new(config), (&*host, 22), remote)).await;
    let mut handle = connecting.map_err(|_elapsed| MachineError::Refused { host: host.to_string(), step: Step::Connect })??;
    match handle.authenticate_publickey(&*user, PrivateKeyWithHashAlg::new(Arc::clone(&key), None)).await? {
        AuthResult::Success => Ok(Machine { host, user, key, kept, handle: Arc::new(handle), forwards }),
        AuthResult::Failure { remaining_methods: _, partial_success: _ } => Err(MachineError::Refused { host: host.to_string(), step: Step::Key { user: user.to_string() } }),
    }
}

/// What one command on a machine wrote to each of its streams, and the status it exited with.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Ran {
    pub out: Vec<u8>,
    pub err: Vec<u8>,
    pub status: u32,
}

/// Runs `command` through the user's shell on an exec channel of its own, `input` streamed on its standard input, which ends after it.
pub async fn ran(machine: &Machine, command: &str, input: impl AsyncRead + Unpin) -> Result<Ran, MachineError> {
    let mut channel = machine.handle.channel_open_session().await?;
    channel.exec(true, command).await?;
    channel.data(input).await?;
    channel.eof().await?;
    let failed = |failed| MachineError::Command { host: machine.host.to_string(), command: command.to_owned(), failed };
    let (mut out, mut err, mut status, mut signal) = (Vec::new(), Vec::new(), None, None);
    while let Some(message) = channel.wait().await {
        match message {
            ChannelMsg::Data { data } => out.extend_from_slice(&data),
            ChannelMsg::ExtendedData { data, ext: 1 } => err.extend_from_slice(&data),
            ChannelMsg::ExitStatus { exit_status } => status = Some(exit_status),
            ChannelMsg::ExitSignal { signal_name, core_dumped: _, error_message: _, lang_tag: _ } => signal = Some(signal_name),
            ChannelMsg::Failure => return Err(failed(Failed::Unrun)),
            _ => {}
        }
    }
    match (status, signal) {
        (Some(status), _) => Ok(Ran { out, err, status }),
        (None, Some(signal)) => Err(failed(Failed::Signalled { signal })),
        (None, None) => Err(failed(Failed::Unended)),
    }
}

/// Writes what `bytes` streams at `path` on a machine with `mode`, beside it first and then renamed over it.
///
/// It writes as root through `sudo -n` where `root` holds and as the login user otherwise, so each folder it makes on the way is owned as the
/// file is. A reader sees the whole file or none, and one command line serves `root` and a user with passwordless sudo alike (drafted decision new-9
/// of `docs/research/phase-07-plan.md` section 09). A user's own file made by root would leave its folders root's, where the user's manager
/// then cannot link a unit (`systemctl --user reenable` on Debian 13's systemd 257, 2026-11-25).
pub async fn written(machine: &Machine, path: &str, mode: u32, root: bool, bytes: impl AsyncRead + Unpin) -> Result<(), MachineError> {
    let (staged, sudo) = (format!("{path}.tmp"), if root { ["sudo", "-n"].as_slice() } else { &[] });
    let install = shlex::try_join(sudo.iter().copied().chain(["install", "-D", "-m", &format!("{mode:04o}"), "/dev/stdin", &staged]))?;
    let command = format!("{install} && {}", shlex::try_join(sudo.iter().copied().chain(["mv", "-f", &staged, path]))?);
    succeeded(machine, &command, ran(machine, &command, bytes).await?).map(drop)
}

/// What `command` wrote on a machine, where it exited 0, or its failure naming it.
pub(crate) fn succeeded(machine: &Machine, command: &str, ran: Ran) -> Result<Ran, MachineError> {
    if ran.status == 0 {
        return Ok(ran);
    }
    let failed = Failed::Exited { status: ran.status, err: String::from_utf8_lossy(&ran.err).into_owned() };
    Err(MachineError::Command { host: machine.host.to_string(), command: command.to_owned(), failed })
}

/// Forwards `port` of the machine's loopback to `local` on this computer, and answers the port its SSH server bound.
///
/// A port of 0 binds a free one, two deploys on one machine each holding their own (gap 04.3 row 06), as the registry's forward does, and a
/// repository's `git daemon` takes its own port on the machine too, so its builder's URL stays one (decision 578), forwarded once per
/// connection. The forward lasts as long as the connection.
pub async fn forwarded(machine: &Machine, port: u32, local: SocketAddr) -> Result<u32, MachineError> {
    if machine.forwards.lock().get(&port) == Some(&local) {
        return Ok(port);
    }
    let bound = machine.handle.tcpip_forward("127.0.0.1", port).await.map_err(|error| match error {
        russh::Error::RequestDenied => MachineError::Refused { host: machine.host.to_string(), step: Step::Forward { port } },
        error => MachineError::Ssh(error),
    })?;
    machine.forwards.lock().insert(bound, local);
    Ok(bound)
}

/// A stream to the machine's Docker, `docker system dial-stdio` on an exec channel of its own, as the Docker CLI reaches a daemon over SSH,
/// since Tailscale SSH forwards no socket outside the user's home, `/tmp`, and `/run/user/<uid>` (trial 06, 2026-11-25).
pub(crate) async fn dial_stdio(machine: &Machine) -> Result<ChannelStream<Msg>, russh::Error> {
    let channel = machine.handle.channel_open_session().await?;
    channel.exec(true, "docker system dial-stdio").await?;
    Ok(channel.into_stream())
}

/// A stream to `address` on the machine over a channel of its own, which its SSH server connects as a TCP client of the machine, as `ssh -L`
/// reaches a loopback port, refused as `ChannelOpenFailure` where nothing there accepts.
pub(crate) async fn direct(machine: &Machine, address: SocketAddr) -> Result<ChannelStream<Msg>, russh::Error> {
    let channel = machine.handle.channel_open_direct_tcpip(address.ip().to_string(), address.port().into(), "127.0.0.1", 0).await?;
    Ok(channel.into_stream())
}
