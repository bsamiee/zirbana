use core::net::Ipv4Addr;
use core::sync::atomic::{AtomicUsize, Ordering};
use core::{error::Error, future::pending, future::ready, num::NonZero};
use std::{io, sync::Arc};

use russh::server::{self, Auth, ChannelOpenHandle, Config, Handler, Msg, Session, VerifiedPublicKey};
use russh::{Channel, keys::Certificate};
use tokio::io::{copy_bidirectional, duplex};
use tokio::net::{TcpListener, TcpStream};
use tokio::sync::{Notify, watch};
use zirbana_ssh::ClientConfig;

use super::{client_config, key};

// --- [FIXTURES] ------------------------------------------------------------------------

struct Gateway;

impl Handler for Gateway {
    type Error = russh::Error;

    fn auth_publickey(&mut self, _: &str, _: VerifiedPublicKey<'_>) -> impl Future<Output = Result<Auth, Self::Error>> + Send { ready(Ok(Auth::Accept)) }

    async fn channel_open_direct_tcpip(&mut self, channel: Channel<Msg>, host: &str, port: u32, _: &str, _: u32, reply: ChannelOpenHandle, _: &mut Session) -> Result<(), Self::Error> {
        let mut target = TcpStream::connect(format!("{host}:{port}")).await?;
        reply.accept().await;
        tokio::spawn(async move { copy_bidirectional(&mut channel.into_stream(), &mut target).await });
        Ok(())
    }
}

pub(super) struct Server {
    pub(super) config: ClientConfig,
    identity: watch::Sender<Arc<Config>>,
    accepted: Arc<AtomicUsize>,
    silence: Arc<Notify>,
}

impl Server {
    pub(super) async fn start(host_key: u8) -> Result<Self, Box<dyn Error>> {
        let listener = TcpListener::bind((Ipv4Addr::LOCALHOST, 0)).await?;
        let port = NonZero::try_from(listener.local_addr()?.port())?;
        let ((identity, presented), accepted, silence) = (watch::channel(presenting(host_key, None)), Arc::new(AtomicUsize::new(0)), Arc::new(Notify::new()));
        let (count, silenced) = (Arc::clone(&accepted), Arc::clone(&silence));
        tokio::spawn(async move {
            while let Ok((mut socket, _)) = listener.accept().await {
                count.fetch_add(1, Ordering::SeqCst);
                let (mut near, far) = duplex(1 << 16);
                let (settings, silenced) = (Arc::clone(&presented.borrow()), Arc::clone(&silenced));
                tokio::spawn(async move { server::start_stream(settings, far, Gateway).await?.1.await });
                tokio::spawn(async move {
                    tokio::select! {
                        ended = copy_bidirectional(&mut socket, &mut near) => ended,
                        () = silenced.notified() => pending::<io::Result<_>>().await,
                    }
                });
            }
        });
        Ok(Self { config: client_config("127.0.0.1", port), identity, accepted, silence })
    }

    pub(super) fn present(&self, host_key: u8, certificate: Option<Certificate>) { drop(self.identity.send_replace(presenting(host_key, certificate))); }

    pub(super) fn accepted(&self) -> usize { self.accepted.load(Ordering::SeqCst) }

    pub(super) fn fall_silent(&self) { self.silence.notify_waiters(); }
}

fn presenting(host_key: u8, certificate: Option<Certificate>) -> Arc<Config> {
    let mut settings = Config::default();
    settings.keys = vec![key(host_key)];
    settings.certificates = certificate.into_iter().collect();
    Arc::new(settings)
}
