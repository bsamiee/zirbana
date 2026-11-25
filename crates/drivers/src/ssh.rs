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
    /// A remote forward, which OpenSSH's `AllowTcpForwarding no` refuses, as Alpine's own `sshd_config` sets it.
    #[error("refused a remote forward: its SSH server needs `AllowTcpForwarding yes`")]
    Forward,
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

/// One authenticated connection to a machine, cloned by each task that opens a channel on it.
#[derive(Clone)]
pub struct Machine {
    host: Arc<str>,
    handle: Arc<Handle<Remote>>,
    forwards: Arc<Mutex<BTreeMap<u32, SocketAddr>>>,
}

/// A connection is its machine's host to a reader, since `russh` writes no `Debug` of its handle.
impl fmt::Debug for Machine {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result { f.debug_struct("Machine").field("host", &self.host).finish_non_exhaustive() }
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
    let config = client::Config { keepalive_interval: Some(Duration::from_secs(15)), keepalive_max: 3, ..client::Config::default() };
    let (host, user) = (Arc::<str>::from(ssh.host.as_ref()), ssh.user.as_deref().unwrap_or("root"));
    let forwards = Arc::<Mutex<BTreeMap<u32, SocketAddr>>>::default();
    let remote = Remote { host: Arc::clone(&host), kept: host_key, forwards: Arc::clone(&forwards), relays: JoinSet::new() };
    let connecting = time::timeout(CONNECT, client::connect(Arc::new(config), (&*host, 22), remote)).await;
    let mut handle = connecting.map_err(|_elapsed| MachineError::Refused { host: host.to_string(), step: Step::Connect })??;
    match handle.authenticate_publickey(user, PrivateKeyWithHashAlg::new(key, None)).await? {
        AuthResult::Success => Ok(Machine { host, handle: Arc::new(handle), forwards }),
        AuthResult::Failure { remaining_methods: _, partial_success: _ } => Err(MachineError::Refused { host: host.to_string(), step: Step::Key { user: user.to_owned() } }),
    }
}

/// What one command on a machine wrote to each of its streams, and the status it exited with.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Ran {
    pub out: Vec<u8>,
    pub err: Vec<u8>,
    pub status: u32,
}

/// Runs `command` through the user's shell on an exec channel of its own, `input` on its standard input, which ends after it.
pub async fn ran(machine: &Machine, command: &str, input: &[u8]) -> Result<Ran, MachineError> {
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

/// Writes `bytes` at `path` on a machine with `mode` and `owner`, beside it first and then renamed over it.
///
/// A reader sees the whole file or none, and one command line serves `root` and a user with passwordless sudo alike (drafted decision new-9
/// of `docs/research/phase-07-plan.md` section 09).
pub async fn written(machine: &Machine, path: &str, mode: u32, owner: &str, bytes: &[u8]) -> Result<(), MachineError> {
    let staged = format!("{path}.tmp");
    let install = shlex::try_join(["sudo", "-n", "install", "-D", "-m", &format!("{mode:04o}"), "-o", owner, "/dev/stdin", &staged])?;
    let command = format!("{install} && {}", shlex::try_join(["sudo", "-n", "mv", "-f", &staged, path])?);
    let Ran { out: _, err, status } = ran(machine, &command, bytes).await?;
    let failed = || MachineError::Command { host: machine.host.to_string(), command, failed: Failed::Exited { status, err: String::from_utf8_lossy(&err).into_owned() } };
    (status == 0).ok_or_else(failed)
}

/// Forwards a port the machine's SSH server binds on its loopback to `local` on this computer, and answers that port.
///
/// The port is 0 in the request, so the server binds a free one, two deploys on one machine each holding their own (gap 04.3 row 06), and the
/// forward lasts as long as the connection.
pub async fn forwarded(machine: &Machine, local: SocketAddr) -> Result<u32, MachineError> {
    let port = machine.handle.tcpip_forward("127.0.0.1", 0).await.map_err(|error| match error {
        russh::Error::RequestDenied => MachineError::Refused { host: machine.host.to_string(), step: Step::Forward },
        error => MachineError::Ssh(error),
    })?;
    machine.forwards.lock().insert(port, local);
    Ok(port)
}

/// A stream to the machine's Docker, `docker system dial-stdio` on an exec channel of its own, as the Docker CLI reaches a daemon over SSH,
/// since Tailscale SSH forwards no socket outside the user's home, `/tmp`, and `/run/user/<uid>` (trial 06, 2026-11-25).
pub(crate) async fn dial_stdio(machine: &Machine) -> Result<ChannelStream<Msg>, russh::Error> {
    let channel = machine.handle.channel_open_session().await?;
    channel.exec(true, "docker system dial-stdio").await?;
    Ok(channel.into_stream())
}
