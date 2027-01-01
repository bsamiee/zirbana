use core::future::{pending, ready};
use core::net::Ipv4Addr;
use core::sync::atomic::{AtomicUsize, Ordering};
use core::{error::Error, num::NonZero, time::Duration};
use std::io;
use std::sync::{Arc, nonpoison::Mutex};

use russh::keys::{Certificate, PrivateKey};
use russh::server::{self, Auth, ChannelOpenHandle, Config, Handler, Msg, Session, VerifiedPublicKey};
use russh::{Channel, ChannelId, Sig};
use tokio::io::{copy_bidirectional, duplex};
use tokio::net::{TcpListener, TcpStream};
use tokio::sync::{Notify, watch};
use tokio::time::timeout;
use zirbana_ssh::{Client, ClientConfig, authentication::generate_key, host_keys::HostKeys};

// --- [TYPES] ---------------------------------------------------------------------------

#[derive(Debug)]
pub struct Server {
    pub config: ClientConfig,
    identity: watch::Sender<Arc<Config>>,
    accepted: Arc<AtomicUsize>,
    silence: Arc<Notify>,
}

impl Server {
    pub async fn start(host_key: PrivateKey, execute: impl FnMut(&str) -> (u32, Vec<u8>) + Send + 'static) -> Result<Self, Box<dyn Error>> {
        let listener = TcpListener::bind((Ipv4Addr::LOCALHOST, 0)).await?;
        let host = Host { login: generate_key(), execute: Arc::new(Mutex::new(execute)) };
        let (port, trust) = (NonZero::try_from(listener.local_addr()?.port())?, HostKeys { accept_new: true, .. });
        let config = ClientConfig { host: "127.0.0.1".into(), port, user: "fixture".into(), auth: host.login.clone().into(), trust, .. };
        let ((identity, presented), accepted, silence) = (watch::channel(presenting(host_key, None)), Arc::new(AtomicUsize::new(0)), Arc::new(Notify::new()));
        let (count, silenced) = (Arc::clone(&accepted), Arc::clone(&silence));
        tokio::spawn(async move {
            while let Ok((mut socket, _)) = listener.accept().await {
                count.fetch_add(1, Ordering::SeqCst);
                let (mut near, far) = duplex(1 << 16);
                let (settings, handler, silenced) = (Arc::clone(&presented.borrow()), host.clone(), Arc::clone(&silenced));
                tokio::spawn(async move { server::start_stream(settings, far, handler).await?.1.await });
                tokio::spawn(async move {
                    tokio::select! {
                        ended = copy_bidirectional(&mut socket, &mut near) => ended,
                        () = silenced.notified() => pending::<io::Result<_>>().await,
                    }
                });
            }
        });
        Ok(Self { config, identity, accepted, silence })
    }

    pub fn accepted(&self) -> usize { self.accepted.load(Ordering::SeqCst) }

    pub fn present(&self, host_key: PrivateKey, certificate: Option<Certificate>) { drop(self.identity.send_replace(presenting(host_key, certificate))); }
    pub fn fall_silent(&self) { self.silence.notify_waiters(); }
}

#[derive(Clone)]
struct Host {
    login: PrivateKey,
    execute: Arc<Mutex<dyn FnMut(&str) -> (u32, Vec<u8>) + Send>>,
}

impl Handler for Host {
    type Error = russh::Error;

    fn auth_publickey(&mut self, _: &str, key: VerifiedPublicKey<'_>) -> impl Future<Output = Result<Auth, Self::Error>> + Send {
        ready(Ok(if key.public_key == self.login.public_key() { Auth::Accept } else { Auth::reject() }))
    }

    async fn channel_open_direct_tcpip(&mut self, channel: Channel<Msg>, host: &str, port: u32, _: &str, _: u32, reply: ChannelOpenHandle, _: &mut Session) -> Result<(), Self::Error> {
        let mut target = TcpStream::connect(format!("{host}:{port}")).await?;
        reply.accept().await;
        tokio::spawn(async move { copy_bidirectional(&mut channel.into_stream(), &mut target).await });
        Ok(())
    }

    async fn channel_open_session(&mut self, _: Channel<Msg>, reply: ChannelOpenHandle, _: &mut Session) -> Result<(), Self::Error> {
        reply.accept().await;
        Ok(())
    }

    fn exec_request(&mut self, channel: ChannelId, command: &[u8], session: &mut Session) -> impl Future<Output = Result<(), Self::Error>> + Send {
        const TERMINATED: u32 = 128 + 15;
        ready(session.channel_success(channel).and_then(|()| {
            let (status, output) = str::from_utf8(command).map_or_else(|error| (127, error.to_string().into_bytes()), |command| (*self.execute.lock())(command));
            match status {
                0 => session.data(channel, output).and_then(|()| session.exit_status_request(channel, status)),
                TERMINATED => session.exit_signal_request(channel, Sig::TERM, false, &String::from_utf8_lossy(&output), ""),
                _ => session.extended_data(channel, 1, output).and_then(|()| session.exit_status_request(channel, status)),
            }?;
            session.eof(channel)?;
            session.close(channel)
        }))
    }
}

// --- [OPERATIONS] ----------------------------------------------------------------------

pub async fn with_host<T>(execute: impl FnMut(&str) -> (u32, Vec<u8>) + Send + 'static, test: impl AsyncFnOnce(Client) -> Result<T, Box<dyn Error>>) -> Result<T, Box<dyn Error>> {
    let server = Server::start(generate_key(), execute).await?;
    timeout(Duration::from_secs(10), async { Box::pin(test(Box::pin(Client::open(server.config)).await?)).await }).await?
}

fn presenting(host_key: PrivateKey, certificate: Option<Certificate>) -> Arc<Config> {
    let mut settings = Config::default();
    settings.keys = vec![host_key];
    settings.certificates = certificate.into_iter().collect();
    Arc::new(settings)
}
