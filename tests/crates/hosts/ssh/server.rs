use core::error::Error;
use core::future::ready;
use core::net::Ipv4Addr;
use core::num::NonZero;
use core::time::Duration;
use std::sync::Arc;

use rand::rand_core::UnwrapErr;
use rand::rngs::SysRng;
use russh::keys::{Algorithm, PrivateKey, PublicKey};
use russh::server::{self, Auth, ChannelOpenHandle, Config, Handler, Msg, Session, VerifiedPublicKey};
use russh::{Channel, ChannelId};
use tokio::net::TcpListener;
use tokio::time::timeout;
use zirbana_ssh::host_keys::HostKeyPolicy;
use zirbana_ssh::{Client, ClientConfig, authentication};

// --- [TYPES] ---------------------------------------------------------------------------

struct Peer {
    login: PublicKey,
    reply: Box<dyn FnMut(&str) -> (u32, Vec<u8>) + Send>,
}

impl Handler for Peer {
    type Error = russh::Error;

    fn auth_publickey(&mut self, _: &str, key: VerifiedPublicKey<'_>) -> impl Future<Output = Result<Auth, Self::Error>> + Send {
        ready(Ok(if key.public_key == &self.login { Auth::Accept } else { Auth::reject() }))
    }

    async fn channel_open_session(&mut self, _: Channel<Msg>, reply: ChannelOpenHandle, _: &mut Session) -> Result<(), Self::Error> {
        reply.accept().await;
        Ok(())
    }

    fn exec_request(&mut self, channel: ChannelId, wire: &[u8], session: &mut Session) -> impl Future<Output = Result<(), Self::Error>> + Send { ready(self.answer(channel, wire, session)) }
}

impl Peer {
    fn answer(&mut self, channel: ChannelId, wire: &[u8], session: &mut Session) -> Result<(), russh::Error> {
        session.channel_success(channel)?;
        let (status, output) = str::from_utf8(wire).map_or_else(|error| (127, error.to_string().into_bytes()), &mut self.reply);
        match status {
            0 => session.data(channel, output)?,
            _ => session.extended_data(channel, 1, output)?,
        }
        session.exit_status_request(channel, status)?;
        session.eof(channel)?;
        session.close(channel)
    }
}

// --- [OPERATIONS] ----------------------------------------------------------------------

pub async fn with_host<T>(reply: impl FnMut(&str) -> (u32, Vec<u8>) + Send + 'static, test: impl AsyncFnOnce(Client) -> Result<T, Box<dyn Error>>) -> Result<T, Box<dyn Error>> {
    let host = PrivateKey::random(&mut UnwrapErr(SysRng), Algorithm::Ed25519)?;
    let login = Arc::new(PrivateKey::random(&mut UnwrapErr(SysRng), Algorithm::Ed25519)?);
    let presented = host.public_key().clone();
    let peer = Peer { login: login.public_key().clone(), reply: Box::new(reply) };
    let listener = TcpListener::bind((Ipv4Addr::LOCALHOST, 0)).await?;
    let port = NonZero::try_from(listener.local_addr()?.port())?;
    let options = ClientConfig::new("127.0.0.1".into(), port, "fixture".into(), authentication::Auth::Key(login), HostKeyPolicy { keys: vec![presented], ..HostKeyPolicy::default() });
    let mut config = Config::default();
    config.keys = vec![host];
    let serve = async {
        let (socket, _) = listener.accept().await?;
        let (_, stream) = server::start_stream(Arc::new(config), socket, peer).await?;
        stream.await?;
        Err::<T, Box<dyn Error>>("SSH fixture disconnected before the operation completed".into())
    };
    timeout(Duration::from_secs(10), async {
        tokio::select! {
            result = async { Box::pin(test(Box::pin(Client::open(options)).await?)).await } => result,
            result = Box::pin(serve) => result,
        }
    })
    .await?
}
