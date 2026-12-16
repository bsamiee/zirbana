use core::net::SocketAddr;
use core::{fmt, future, iter};
use std::borrow::Cow;
use std::collections::BTreeMap;
use std::error::Report;
use std::sync::Arc;
use std::sync::nonpoison::Mutex;
use std::{io, panic};

use russh::client::{self, AuthResult, ChannelOpenHandle, Handle, Msg, Session};
use russh::keys::{HashAlg, PrivateKey, PrivateKeyWithHashAlg, PublicKey, PublicKeyOrCertificate};
use russh::{Channel, ChannelOpenFailure, Preferred};
use rustix::net::sockopt;
use tokio::net::TcpStream;
use tokio::task::JoinSet;
use zirbana_document::Ssh;

use crate::SshError;

// --- [SERVICES] ------------------------------------------------------------------------

#[derive(Clone)]
pub struct Connection {
    pub(crate) host: Arc<str>,
    user: Arc<str>,
    key: Arc<PrivateKey>,
    kept: PublicKey,
    pub(crate) handle: Arc<Handle<Handler>>,
    pub(crate) forwards: Arc<Mutex<BTreeMap<u32, SocketAddr>>>,
}

impl Connection {
    #[must_use]
    pub fn host(&self) -> &str { &self.host }

    #[must_use]
    pub fn user(&self) -> &str { &self.user }
}

impl fmt::Debug for Connection {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result { f.debug_struct("Connection").field("host", &self.host).field("user", &self.user).finish_non_exhaustive() }
}

pub(crate) struct Handler {
    host: Arc<str>,
    kept: PublicKey,
    forwards: Arc<Mutex<BTreeMap<u32, SocketAddr>>>,
    relays: JoinSet<()>,
}

impl client::Handler for Handler {
    type Error = SshError;

    fn check_server_key(&mut self, server_public_key: &PublicKeyOrCertificate) -> impl Future<Output = Result<bool, SshError>> + Send {
        let presented = match server_public_key {
            PublicKeyOrCertificate::PublicKey { key, hash_alg: _ } => key.key_data(),
            PublicKeyOrCertificate::Certificate(certificate) => certificate.public_key(),
        };
        let refused = || SshError::HostKey { host: self.host.to_string(), kept: Box::new(self.kept.fingerprint(HashAlg::Sha256)), presented: Box::new(presented.fingerprint(HashAlg::Sha256)) };
        future::ready((presented == self.kept.key_data()).ok_or_else(refused).map(|()| true))
    }

    fn server_channel_open_forwarded_tcpip(
        &mut self,
        channel: Channel<Msg>,
        _connected_address: &str,
        connected_port: u32,
        _originator_address: &str,
        _originator_port: u32,
        reply: ChannelOpenHandle,
        _session: &mut Session,
    ) -> impl Future<Output = Result<(), SshError>> + Send {
        let local = self.forwards.lock().get(&connected_port).copied();
        local.map(|local| (local, channel, reply)).into_iter().for_each(|(local, channel, reply)| {
            let panicked = iter::from_fn(|| self.relays.try_join_next()).filter_map(Result::err).find(tokio::task::JoinError::is_panic);
            let relay = async move {
                let relayed = match TcpStream::connect(local).await {
                    Ok(mut stream) => {
                        reply.accept().await;
                        tokio::io::copy_bidirectional(&mut channel.into_stream(), &mut stream).await.map(drop)
                    }
                    Err(refused) => {
                        reply.reject(ChannelOpenFailure::ConnectFailed).await;
                        Err(refused)
                    }
                };
                relayed.unwrap_or_else(|error| tracing::warn!(%local, error = %Report::new(&error), "a forwarded connection ended in failure"));
            };
            match panicked {
                Some(failed) => panic::resume_unwind(failed.into_panic()),
                None => self.relays.spawn(relay),
            };
        });
        future::ready(Ok(()))
    }
}

// --- [OPERATIONS] ----------------------------------------------------------------------

pub async fn connected(ssh: &Ssh, key: Arc<PrivateKey>, host_key: PublicKey) -> Result<Connection, SshError> { connecting(ssh.host.as_ref().into(), ssh.user.as_ref().into(), key, host_key).await }

pub async fn again(connection: &Connection) -> Result<Connection, SshError> { connecting(connection.host.clone(), connection.user.clone(), connection.key.clone(), connection.kept.clone()).await }

async fn connecting(host: Arc<str>, user: Arc<str>, key: Arc<PrivateKey>, kept: PublicKey) -> Result<Connection, SshError> {
    let preferred = Preferred { key: Cow::Owned(vec![kept.algorithm()]), ..Preferred::default() };
    let config = client::Config { preferred, ..client::Config::default() };
    let forwards = Arc::<Mutex<BTreeMap<u32, SocketAddr>>>::default();
    let remote = Handler { host: host.clone(), kept: kept.clone(), forwards: forwards.clone(), relays: JoinSet::new() };
    let opened = async {
        let stream = TcpStream::connect((&*host, 22)).await?;
        stream.set_nodelay(true)?;
        sockopt::set_socket_keepalive(&stream, true)?;
        Ok::<_, io::Error>(stream)
    };
    let stream = opened.await.map_err(|source| SshError::Unreached { host: host.to_string(), source })?;
    let mut handle = client::connect_stream(Arc::new(config), stream, remote).await?;
    match handle.authenticate_publickey(&*user, PrivateKeyWithHashAlg::new(key.clone(), None)).await? {
        AuthResult::Success => Ok(Connection { host, user, key, kept, handle: Arc::new(handle), forwards }),
        AuthResult::Failure { remaining_methods: _, partial_success: _ } => Err(SshError::Login { host: host.to_string(), user: user.to_string() }),
    }
}
