use core::net::SocketAddr;
use core::time::Duration;
use std::io;
use std::sync::Arc;

use futures::future::select_ok;
use http::Uri;
use nonempty_collections::NEVec;
use secrecy::SecretString;
use tokio::io::{AsyncRead, AsyncWrite};
use tokio::time::sleep;
use zirbana_kubernetes::{Cluster, Config, kubeconfig};
use zirbana_machine::Machine;

use crate::errors::K3sError;
use crate::etcd;
use crate::members::KUBECONFIG;

// --- [OPERATIONS] ----------------------------------------------------------------------

pub async fn connect(servers: NEVec<Machine>) -> Result<Cluster, K3sError> {
    let servers = servers.into_iter().collect::<Arc<[_]>>();
    let (config, address) = first(&servers, login).await?;
    let open = move || {
        let servers = Arc::clone(&servers);
        async move { first(&servers, |server| tunnel(server, address)).await.map_err(io::Error::other) }
    };
    Ok(Cluster::tunneled(config, open)?)
}

pub(crate) fn address(server: &Uri) -> Option<SocketAddr> { server.authority()?.as_str().parse().ok() }

async fn first<T, Attempt>(servers: &[Machine], attempt: impl Fn(Machine) -> Attempt + Sync) -> Result<T, K3sError>
where
    T: Send,
    Attempt: Future<Output = Result<T, K3sError>> + Send,
{
    const STAGGER: Duration = Duration::from_millis(250);
    let attempt = &attempt;
    let attempts = servers.iter().zip(0_u32..).map(|(server, rank)| {
        Box::pin(async move {
            sleep(STAGGER * rank).await;
            attempt(server.current().await?).await
        })
    });
    select_ok(attempts).await.map(|(answer, _)| answer)
}

async fn login(server: Machine) -> Result<(Config, SocketAddr), K3sError> {
    let malformed = |source| server.malformed("login to its cluster", source);
    let login = server.root().read(KUBECONFIG).await?.ok_or_else(|| K3sError::Unstarted { host: server.host().into_owned() })?;
    let login = String::from_utf8(login).map_err(|source| malformed(Some(source.utf8_error().into())))?;
    let config = kubeconfig(&SecretString::from(login), None).await?;
    let address = address(&config.cluster_url).ok_or_else(|| malformed(None))?;
    give_way(&server, address).await;
    Ok((config, address))
}

async fn tunnel(server: Machine, address: SocketAddr) -> Result<impl AsyncRead + AsyncWrite + Send + Unpin, K3sError> {
    give_way(&server, address).await;
    Ok(server.connect(address).await?)
}

async fn give_way(server: &Machine, address: SocketAddr) {
    const HANDICAP: Duration = Duration::from_secs(2);
    if !etcd::is_ready(server, address.ip()).await {
        sleep(HANDICAP).await;
    }
}
