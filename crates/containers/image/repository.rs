use core::net::{Ipv4Addr, SocketAddr};
use core::num::{NonZero, ParseIntError};
use core::ops::RangeInclusive;
use std::error::Report;
use std::ffi::{OsStr, OsString};
use std::io;
use std::net::TcpStream;
use std::os::fd::OwnedFd;
use std::os::unix::ffi::OsStrExt;
use std::path::PathBuf;
use std::process::Stdio;

use futures::{StreamExt, TryStreamExt, stream};
use gix::bstr::ByteSlice;
use hmac_sha256::Hash;
use sysctl::{Ctl, Sysctl};
use tokio::net::TcpListener;
use tokio::process::Command;
use tokio::task::JoinError;
use tokio_util::task::AbortOnDropHandle;

use crate::error::ImageError;
use crate::snapshot::Snapshot;

// --- [SERVICES] ------------------------------------------------------------------------

#[derive(Debug)]
pub struct RepositoryServer {
    pub address: SocketAddr,
    pub path: String,
    accepting: AbortOnDropHandle<()>,
}

impl RepositoryServer {
    pub async fn close(self) -> Result<(), JoinError> {
        self.accepting.abort();
        match self.accepting.await {
            Err(error) if error.is_cancelled() => Ok(()),
            result => result,
        }
    }
}

// --- [OPERATIONS] ----------------------------------------------------------------------

pub async fn serve_repository(snapshot: &Snapshot) -> Result<RepositoryServer, ImageError> {
    fn read_ephemeral_ports() -> Result<RangeInclusive<u16>, ImageError> {
        let keys: &[&'static str] = cfg_select! {
            target_os = "macos" => &["net.inet.ip.portrange.first", "net.inet.ip.portrange.last"],
            target_os = "linux" => &["net.ipv4.ip_local_port_range"],
        };
        let read = |&key: &&'static str| Ctl::new(key).and_then(|control| control.value_string()).map_err(|source| ImageError::Sysctl { key, source });
        let stated = keys.iter().map(read).collect::<Result<Vec<_>, _>>()?.join(" ");
        let bounds = stated.split_ascii_whitespace().map(str::parse::<u16>).collect::<Result<Vec<_>, _>>();
        match bounds.as_deref() {
            Ok(&[first, last]) if first <= last => Ok(first..=last),
            Ok(_) | Err(ParseIntError { .. }) => Err(ImageError::Unranged { stated }),
        }
    }
    async fn accepted(listener: TcpListener, repository: PathBuf, capacity: NonZero<usize>) {
        let mut interpolated = OsString::from("--interpolated-path=");
        interpolated.push(OsStr::from_bytes(&repository.as_os_str().as_bytes().replace("%", "%%")));
        let session = |stream: TcpStream| {
            stream.set_nonblocking(false)?;
            let output = OwnedFd::from(stream.try_clone()?);
            let daemon = ["daemon", "--inetd", "--export-all", "--strict-paths"];
            Command::new("git").args(daemon).arg(&interpolated).arg(&repository).stdin(OwnedFd::from(stream)).stdout(output).stderr(Stdio::null()).kill_on_drop(true).spawn()
        };
        let incoming = stream::try_unfold(listener, async |socket| socket.accept().await.map(|(connection, _)| Some((connection, socket))));
        incoming
            .try_for_each_concurrent(capacity.get(), async |connection| {
                match connection.into_std().and_then(session) {
                    Ok(mut daemon) => daemon.wait().await.map_or_else(|error| tracing::warn!(error = %Report::new(&error), "git daemon ended"), drop),
                    Err(error) => tracing::warn!(error = %Report::new(&error), "git daemon took no connection"),
                }
                Ok(())
            })
            .await
            .unwrap_or_else(|error| tracing::warn!(error = %Report::new(&error), "repository listener stopped"));
    }
    let repository = fs_err::tokio::canonicalize(&snapshot.repository).await?;
    let digest = Hash::hash(repository.as_os_str().as_bytes());
    let ports = read_ephemeral_ports()?;
    let drawn = usize::from(u16::from_be_bytes([digest[0], digest[1]])) % ports.len();
    let path = hex::encode(digest);
    let candidates = stream::iter(ports.clone().cycle().skip(drawn).take(ports.len())).then(async |port| {
        let bound = TcpListener::bind(SocketAddr::from((Ipv4Addr::LOCALHOST, port))).await;
        let listener = match bound {
            Err(error) if error.kind() == io::ErrorKind::AddrInUse => None,
            bound => Some(bound?),
        };
        listener
            .map(|listener| {
                let shared = cfg_select! {
                    target_os = "macos" => {{
                        let wildcard = tokio::net::TcpSocket::new_v4()?;
                        wildcard.set_reuseaddr(true)?;
                        match wildcard.bind(SocketAddr::from((Ipv4Addr::UNSPECIFIED, port))) {
                            Ok(()) => Ok(false),
                            Err(error) if error.kind() == io::ErrorKind::AddrInUse => Ok(true),
                            Err(error) => Err(error),
                        }?
                    }}
                    _ => false,
                };
                Ok::<_, io::Error>((!shared).then_some(listener))
            })
            .transpose()
            .map(Option::flatten)
    });
    let available = candidates.filter_map(|result| core::future::ready(result.transpose()));
    let listener = core::pin::pin!(available).next().await.transpose()?.ok_or(io::ErrorKind::AddrInUse).map_err(io::Error::from)?;
    let address = listener.local_addr()?;
    let capacity = std::thread::available_parallelism()?;
    let accepting = AbortOnDropHandle::new(tokio::spawn(accepted(listener, repository, capacity)));
    Ok(RepositoryServer { address, path, accepting })
}
