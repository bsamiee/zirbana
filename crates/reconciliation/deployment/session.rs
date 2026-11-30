use core::time::Duration;
use std::env;
use std::io::ErrorKind;
use std::path::Path;
use std::process::Stdio;

use futures::{SinkExt as _, StreamExt as _};
use jsonrpsee_types::{Id, Request, Response, ResponsePayload, TwoPointZero};
use serde::Deserialize;
use tokio::net::UnixStream;
use tokio::net::unix::pipe;
use tokio::process::Command;
use tokio::time;
use tokio_util::codec::{Framed, FramedRead, LinesCodec};
use zirbana_document::{HoldParams, Label, ServeMethod, read};
use zirbana_plan::{EngineHome, Own, SESSION, Subfolder, kept};

use crate::host::locked;
use crate::{DeploymentError, Exchange, Operation, Program};

// --- [CONSTANTS] -----------------------------------------------------------------------

pub const VERSION: &str = env!("CARGO_PKG_VERSION");

// --- [OPERATIONS] ----------------------------------------------------------------------

#[must_use]
pub fn codec() -> LinesCodec {
    const LIMIT: usize = 1 << 20;
    LinesCodec::new_with_max_length(LIMIT)
}

pub async fn held(home: &Path, label: &Label) -> Result<(Framed<UnixStream, LinesCodec>, String), DeploymentError> {
    fn parsed<'line, T>(line: &'line str, exchange: Exchange) -> Result<Response<'line, T>, DeploymentError>
    where T: Deserialize<'line> + Clone {
        read(line.as_bytes()).map_err(|source| DeploymentError::Decode { exchange, source })
    }
    async fn connected(socket: &Path) -> Result<Option<UnixStream>, DeploymentError> {
        match UnixStream::connect(socket).await {
            Ok(connection) => Ok(Some(connection)),
            Err(absent) if matches!(absent.kind(), ErrorKind::NotFound | ErrorKind::ConnectionRefused) => Ok(None),
            Err(source) => Err(DeploymentError::Io { operation: Operation::Connect(socket.to_owned()), source }),
        }
    }
    async fn started(home: &Path, socket: &Path) -> Result<UnixStream, DeploymentError> {
        let starting = |source| DeploymentError::Io { operation: Operation::Start(Program::Session), source };
        fs_err::tokio::create_dir_all(kept(EngineHome::User(home), Own::In(Subfolder::Logs))).await?;
        let log = fs_err::tokio::OpenOptions::new().create(true).append(true).open(kept(EngineHome::User(home), Own::Log { name: SESSION })).await?.into_std().await.into_file();
        let (writer, reader) = pipe::pipe().map_err(starting)?;
        Command::new(env::current_exe().map_err(starting)?)
            .args(["session", "serve", "--home"])
            .arg(home)
            .stdin(Stdio::null())
            .stdout(writer.into_blocking_fd().map_err(starting)?)
            .stderr(log)
            .spawn()
            .map_err(starting)?;
        let line = time::timeout(Duration::from_secs(5), FramedRead::new(reader, codec()).next()).await.map_err(|elapsed| starting(elapsed.into()))?;
        let line = line.transpose()?.ok_or(DeploymentError::Closed { exchange: Exchange::Start })?;
        match parsed::<&str>(&line, Exchange::Start)?.payload {
            ResponsePayload::Success(_) => UnixStream::connect(socket).await.map_err(|source| DeploymentError::Io { operation: Operation::Connect(socket.to_owned()), source }),
            ResponsePayload::Error(answer) => Err(DeploymentError::Unserved { exchange: Exchange::Start, answer: answer.into_owned() }),
        }
    }
    let (socket, guard) = (kept(EngineHome::User(home), Own::Socket { version: VERSION }), kept(EngineHome::User(home), Own::SocketLock { version: VERSION }));
    let shared = locked(guard.clone(), fs_err::File::lock_shared).await?;
    let (connection, _holding) = if let Some(connection) = connected(&socket).await? {
        (connection, shared)
    } else {
        drop(shared);
        let exclusive = locked(guard, fs_err::File::lock).await?;
        let found = connected(&socket).await?;
        let connection = if let Some(connection) = found { connection } else { started(home, &socket).await? };
        (connection, exclusive)
    };
    let mut framed = Framed::new(connection, codec());
    let params = serde_json::value::to_raw_value(&HoldParams { label: label.clone() })?;
    framed.send(serde_json::to_string(&Request::borrowed(&ServeMethod::Hold.to_string(), Some(&params), Id::Number(0)))?).await?;
    let answer = framed.next().await.transpose()?.ok_or(DeploymentError::Closed { exchange: Exchange::Hold })?;
    match parsed::<Label>(&answer, Exchange::Hold)? {
        Response { jsonrpc: Some(TwoPointZero), payload: ResponsePayload::Success(answered), id: Id::Number(0), extensions: _ } if *answered == *label => Ok((framed, answer)),
        Response { jsonrpc: _, payload: ResponsePayload::Error(answer), id: _, extensions: _ } => Err(DeploymentError::Unserved { exchange: Exchange::Hold, answer: answer.into_owned() }),
        Response { jsonrpc: _, payload: ResponsePayload::Success(_), id: _, extensions: _ } => Err(DeploymentError::Unheld { label: label.clone() }),
    }
}
