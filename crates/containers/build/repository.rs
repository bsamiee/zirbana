use core::net::{Ipv4Addr, SocketAddr};
use core::num::{NonZero, ParseIntError};
use core::ops::RangeInclusive;
use std::error::Report;
use std::ffi::{OsStr, OsString};
use std::io;
use std::net::{Shutdown, TcpStream};
use std::os::fd::OwnedFd;
use std::os::unix::ffi::OsStrExt;
use std::path::PathBuf;
use std::process::Stdio;

use futures::{StreamExt, stream};
use gix::bstr::ByteSlice;
use sysctl::{Ctl, Sysctl};
use tokio::net::TcpListener;
use tokio::process::Command;
use tokio::task::JoinHandle;
use tokio_util::sync::{CancellationToken, DropGuard};

use crate::errors::ImageError;
use crate::snapshot::Snapshot;

// --- [SERVICES] ------------------------------------------------------------------------

#[derive(Debug)]
pub struct Server {
    pub address: SocketAddr,
    pub path: String,
    stop: DropGuard,
    accepting: JoinHandle<io::Result<()>>,
}

impl Server {
    pub async fn close(self) -> io::Result<()> {
        drop(self.stop);
        self.accepting.await.map_err(io::Error::other)?
    }
}

// --- [OPERATIONS] ----------------------------------------------------------------------

pub async fn serve(snapshot: &Snapshot) -> Result<Server, ImageError> {
    fn read_ephemeral_ports() -> Result<RangeInclusive<u16>, ImageError> {
        let keys: &[&'static str] = cfg_select! {
            target_os = "macos" => &["net.inet.ip.portrange.first", "net.inet.ip.portrange.last"],
            target_os = "linux" => &["net.ipv4.ip_local_port_range"],
        };
        let read = |&key: &&'static str| Ctl::new(key).and_then(|control| control.value_string()).map_err(|source| ImageError::Sysctl { key, source });
        let stated = keys.iter().map(read).collect::<Result<Vec<_>, _>>()?.join(" ");
        let bounds = stated.split_ascii_whitespace().map(str::parse::<u16>).collect::<Result<Vec<_>, _>>();
        match bounds.as_deref() {
            Ok(&[first, last]) if first > 0 && first <= last => Ok(first..=last),
            Ok(_) | Err(ParseIntError { .. }) => Err(ImageError::Unranged { stated }),
        }
    }
    async fn accepted(listener: TcpListener, repository: PathBuf, capacity: NonZero<usize>, stopped: CancellationToken) -> io::Result<()> {
        let mut interpolated = OsString::from("--interpolated-path=");
        interpolated.push(OsStr::from_bytes(&repository.as_os_str().as_bytes().replace("%", "%%")));
        let session = move |stream: TcpStream| {
            stream.set_nonblocking(false)?;
            let input = OwnedFd::from(stream.try_clone()?);
            let output = OwnedFd::from(stream.try_clone()?);
            let daemon = ["daemon", "--inetd", "--export-all", "--strict-paths"];
            Command::new("git").args(daemon).arg(&interpolated).arg(&repository).stdin(input).stdout(output).stderr(Stdio::null()).kill_on_drop(true).spawn().map(|child| (child, stream))
        };
        let incoming = stream::try_unfold((listener, stopped.clone()), async |(socket, cancelled)| {
            tokio::select! {
                biased;
                () = cancelled.cancelled() => Ok(None),
                accepted = socket.accept() => match accepted {
                    Ok((connection, _)) => Ok(Some((connection, (socket, cancelled)))),
                    Err(error) => {
                        cancelled.cancel();
                        Err(error)
                    }
                },
            }
        });
        incoming
            .map(move |connection| {
                let daemon = connection.map(|socket| (!stopped.is_cancelled()).then(|| socket.into_std().and_then(&session)));
                let cancelled = stopped.clone();
                async move {
                    match daemon? {
                        Some(Ok((mut child, stream))) => {
                            let result = tokio::select! {
                                () = cancelled.cancelled() => {
                                    let closed = match stream.shutdown(Shutdown::Both) {
                                        Err(error) if error.kind() == io::ErrorKind::NotConnected => Ok(()),
                                        closed => closed,
                                    };
                                    child.kill().await.and(closed)
                                }
                                waited = child.wait() => waited.map(drop),
                            };
                            result.unwrap_or_else(|error| tracing::warn!(error = %Report::new(&error), "git daemon ended"));
                        }
                        Some(Err(error)) => tracing::warn!(error = %Report::new(&error), "git daemon took no connection"),
                        None => {}
                    }
                    Ok(())
                }
            })
            .buffer_unordered(capacity.get())
            .fold(Ok(()), async |outcome, next| outcome.and(next))
            .await
    }
    let repository = fs_err::tokio::canonicalize(&snapshot.repository).await?;
    let prefix = snapshot.commit.as_bytes().first_chunk::<2>().copied().ok_or_else(|| ImageError::Unanswered { subject: snapshot.commit.to_string() })?;
    let ports = read_ephemeral_ports()?;
    let drawn = usize::from(u16::from_be_bytes(prefix)) % ports.len();
    let path = snapshot.commit.to_string();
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
    let stopped = CancellationToken::new();
    let stop = stopped.clone().drop_guard();
    let storage = snapshot.storage.clone();
    let accepting = tokio::spawn(async move {
        let result = accepted(listener, repository, capacity, stopped).await;
        drop(storage);
        result
    });
    Ok(Server { address, path, stop, accepting })
}
