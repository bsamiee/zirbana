use core::net::{Ipv4Addr, SocketAddr};
use core::{any::Any, num::NonZero, time::Duration};
use std::{ffi::OsString, io::ErrorKind, sync::Arc};

use async_trait::async_trait;
use zirbana_ssh::{Client, SshError};
use zirbana_terminal::process::{CommandError, Process};

use crate::errors::{ConnectionError, MachineError};
use crate::machine::{Connection, Duplex, Endpoint, Forward, Machine};

// --- [OPERATIONS] ----------------------------------------------------------------------

impl Machine {
    pub fn client(&self) -> Option<&Client> {
        let connection: &dyn Any = self.connection.as_deref()?;
        connection.downcast_ref()
    }
}

#[async_trait]
impl Connection for Client {
    fn host(&self) -> &str { &self.config().host }

    fn is_root(&self) -> bool { &*self.config().user == "root" }

    fn is_closed(&self) -> bool { Self::is_closed(self) }

    fn is_same_host(&self, other: &dyn Connection) -> bool {
        let other: &dyn Any = other;
        other.downcast_ref::<Self>().is_some_and(|other| self.host_key() == other.host_key())
    }

    fn keepalive(&self) -> Option<(Duration, Duration)> {
        let config = self.config();
        config.keepalive.map(|interval| (interval, interval.saturating_mul(config.unanswered.get().saturating_add(2))))
    }

    fn keep_open(&self) -> Option<Box<dyn Send + Sync>> { Some(Box::new(self.background_task())) }

    async fn current(&self) -> Result<Arc<dyn Connection>, MachineError> { Ok(Arc::new(Self::current(self).await.map_err(|failure| MachineError::Connection(failure))?)) }

    async fn reconnect(&self) -> Result<Arc<dyn Connection>, MachineError> { Ok(Arc::new(Self::reconnect(self).await?)) }

    async fn open(&self, name: String, command: Vec<OsString>) -> Result<Process<MachineError>, MachineError> { Ok(renamed(self.process(command).await?, name)) }

    async fn hold(&self, name: String, command: Vec<OsString>) -> Result<Process<MachineError>, MachineError> { Ok(renamed(Self::hold(self, command).await?, name)) }

    async fn connect(&self, endpoint: Endpoint) -> Result<Box<dyn Duplex>, MachineError> { Ok(Box::new(self.direct(endpoint.into()).await?)) }

    async fn expose(&self, target: SocketAddr) -> Result<Forward, MachineError> {
        let forward = self.listen(SocketAddr::from((Ipv4Addr::LOCALHOST, 0)).into()).await?.forward(target.into());
        let port = forward.address.port().map_or_default(NonZero::get);
        Ok(Forward::new((Ipv4Addr::LOCALHOST, port).into(), forward))
    }
}

impl From<Endpoint> for zirbana_ssh::Endpoint {
    fn from(endpoint: Endpoint) -> Self {
        match endpoint {
            Endpoint::Tcp(address) => address.into(),
            Endpoint::Named { host, port } => Self::Tcp { host: host.into(), port },
            Endpoint::Unix(path) => Self::Unix(path),
        }
    }
}

fn renamed(process: Process<SshError>, name: String) -> Process<MachineError> {
    process.map_err(move |failure| match failure {
        SshError::Command { host, source } => MachineError::Command { host, source: CommandError { command: name.clone(), ..source } },
        SshError::NoExitStatus { host, reason, stderr, source, .. } => SshError::NoExitStatus { host, command: name.clone(), reason, stderr, source }.into(),
        failure => failure.into(),
    })
}

// --- [ERRORS]

impl ConnectionError for SshError {
    fn kind(&self) -> ErrorKind { Self::kind(self) }

    fn is_login_refused(&self) -> bool { Self::is_login_refused(self) }

    fn is_channel_refused(&self) -> bool { matches!(self, Self::ChannelOpen { target: Some(_), .. } | Self::Forward { .. }) }

    fn is_retryable(&self) -> bool { Self::is_retryable(self) }
}

impl From<SshError> for MachineError {
    fn from(failure: SshError) -> Self {
        match failure {
            SshError::Command { host, source } => Self::Command { host, source },
            failure => Self::Connection(Arc::new(failure)),
        }
    }
}
