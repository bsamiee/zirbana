use core::{error::Error, future::ready, net::Ipv4Addr, num::NonZero, time::Duration};
use std::sync::Arc;

use rand::{rand_core::UnwrapErr, rngs::SysRng};
use russh::keys::{Algorithm, PrivateKey, PublicKey};
use russh::server::{self, Auth, ChannelOpenHandle, Config, Handler, Msg, Session, VerifiedPublicKey};
use russh::{Channel, ChannelId};
use tokio::{net::TcpListener, time::timeout};
use zirbana_ssh::host_keys::{HostKeys, Trust};
use zirbana_ssh::{Client, ClientConfig};

// --- [TYPES] ---------------------------------------------------------------------------

struct CommandServer {
    authorized_key: PublicKey,
    execute: Box<dyn FnMut(&str) -> (u32, Vec<u8>) + Send>,
    unanswered: Vec<ChannelOpenHandle>,
}

impl Handler for CommandServer {
    type Error = russh::Error;

    fn auth_publickey(&mut self, _: &str, key: VerifiedPublicKey<'_>) -> impl Future<Output = Result<Auth, Self::Error>> + Send {
        ready(Ok(if key.public_key == &self.authorized_key { Auth::Accept } else { Auth::reject() }))
    }

    async fn channel_open_session(&mut self, _: Channel<Msg>, reply: ChannelOpenHandle, _: &mut Session) -> Result<(), Self::Error> {
        reply.accept().await;
        Ok(())
    }

    fn channel_open_direct_tcpip(&mut self, _: Channel<Msg>, _: &str, _: u32, _: &str, _: u32, reply: ChannelOpenHandle, _: &mut Session) -> impl Future<Output = Result<(), Self::Error>> + Send {
        self.unanswered.push(reply);
        ready(Ok(()))
    }

    fn exec_request(&mut self, channel: ChannelId, command: &[u8], session: &mut Session) -> impl Future<Output = Result<(), Self::Error>> + Send {
        ready(session.channel_success(channel).and_then(|()| {
            let (status, output) = str::from_utf8(command).map_or_else(|error| (127, error.to_string().into_bytes()), &mut self.execute);
            match status {
                0 => session.data(channel, output)?,
                _ => session.extended_data(channel, 1, output)?,
            }
            session.exit_status_request(channel, status)?;
            session.eof(channel)?;
            session.close(channel)
        }))
    }
}

// --- [OPERATIONS] ----------------------------------------------------------------------

pub async fn with_host<T>(execute: impl FnMut(&str) -> (u32, Vec<u8>) + Send + 'static, test: impl AsyncFnOnce(Client) -> Result<T, Box<dyn Error>>) -> Result<T, Box<dyn Error>> {
    let generate_key = || PrivateKey::random(&mut UnwrapErr(SysRng), Algorithm::Ed25519);
    let (host_key, login) = (generate_key()?, generate_key()?);
    let handler = CommandServer { authorized_key: login.public_key().clone(), execute: Box::new(execute), unanswered: Vec::new() };
    let listener = TcpListener::bind((Ipv4Addr::LOCALHOST, 0)).await?;
    let address = listener.local_addr()?;
    let trust = Trust::Keys(HostKeys { keys: vec![host_key.public_key().clone()], .. });
    let options = ClientConfig { host: address.ip().to_string().into(), port: NonZero::try_from(address.port())?, user: "fixture".into(), auth: login.into(), trust, .. };
    let mut config = Config::default();
    config.keys = vec![host_key];
    let serve = async {
        let (socket, _) = listener.accept().await?;
        let (_, stream) = server::start_stream(Arc::new(config), socket, handler).await?;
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
