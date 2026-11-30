use core::cell::{Cell, OnceCell, RefCell};
use std::collections::BTreeMap;
use std::os::unix::process::parent_id;
use std::path::Path;

use derive_more::FromStrError;
use futures::stream::FuturesUnordered;
use futures::{SinkExt as _, StreamExt as _};
use jsonrpsee_types::{ErrorCode, ErrorObject, ErrorObjectOwned, Id};
use secrecy::ExposeSecret as _;
use serde_json::value::RawValue;
use sysinfo::{Pid, Process, ProcessRefreshKind, ProcessesToUpdate, System};
use tokio_util::codec::{Framed, LinesCodecError};
use zirbana_deployment::{DeploymentError, Exchange, codec, held, processors, release_fixture, start_fixture, unread};
use zirbana_docker::{DockerError, endpoint, local};
use zirbana_document::{AttachMethod, FixtureParams, FixtureResult, ReleaseParams, SYSTEM};
use zirbana_plan::EngineHome;

use crate::labels::label;
use crate::serve::{decoded, internal, refusal, requested, response};
use crate::{Operation, SessionError, runtime};

// --- [OPERATIONS] ----------------------------------------------------------------------

pub fn attach(home: &Path) -> Result<(), SessionError> {
    let caller = Pid::from_u32(parent_id());
    let unlisted = |pid: Pid, source| SessionError::Process { pid: pid.as_u32(), source };
    let mut system = System::new().map_err(|source| unlisted(caller, Some(source)))?;
    system.refresh_processes_specifics(ProcessesToUpdate::Some(&[caller]), false, ProcessRefreshKind::nothing());
    let runner = system.process(caller).and_then(Process::parent).ok_or_else(|| unlisted(caller, None))?;
    system.refresh_processes_specifics(ProcessesToUpdate::Some(&[runner]), false, ProcessRefreshKind::nothing());
    let start = system.process(runner).map(Process::start_time).filter(|start| *start > 0).ok_or_else(|| unlisted(runner, None))?;
    let mine = label(runner.as_u32(), start, rustix::process::getpgrp().as_raw_pid().cast_unsigned());
    let relaying = |source| SessionError::Io { operation: Operation::Relay, source };
    let relayed = |sent: Result<(), LinesCodecError>| match sent {
        Ok(()) => Ok(()),
        Err(LinesCodecError::Io(source)) => unread(Err(source)).map_err(relaying),
        Err(refused @ LinesCodecError::MaxLineLengthExceeded) => Err(DeploymentError::Line(refused).into()),
    };
    let (runtime, bound) = (runtime()?, processors()?);
    let outcome: Result<(), SessionError> = runtime.block_on(async {
        let (mut session, hold) = held(home, &mine).await?;
        let docker = local(SYSTEM, EngineHome::User(home))
            .await
            .map_err(DeploymentError::from)?
            .ok_or_else(|| DeploymentError::from(DockerError::Stopped { socket: endpoint(SYSTEM, EngineHome::User(home)) }))?;
        let mut lines = Framed::new(tokio::io::join(tokio::io::stdin(), tokio::io::stdout()), codec());
        relayed(lines.send(hold).await)?;
        let (fixtures, next, root) = (RefCell::new(BTreeMap::new()), Cell::new(1), OnceCell::new());
        let fixed = async |params: Option<&RawValue>| -> Result<FixtureResult, ErrorObjectOwned> {
            let asked = decoded::<FixtureParams>(params)?;
            let handle = next.replace(next.get() + 1);
            let (taken, values) = Box::pin(start_fixture(&docker, home, &mine, handle, &root, &asked, bound)).await.map_err(|error| internal(&error))?;
            fixtures.borrow_mut().insert(handle, taken);
            let values = values.iter().map(|(property, value)| (*property, value.expose_secret().to_owned())).collect();
            Ok(FixtureResult { handle, values })
        };
        let released = async |params: Option<&RawValue>| -> Result<(), ErrorObjectOwned> {
            let ReleaseParams { handle } = decoded(params)?;
            let kept = fixtures.borrow_mut().remove(&handle).ok_or_else(|| ErrorObject::owned(ErrorCode::InvalidParams.code(), ErrorCode::InvalidParams.message(), Some("handle")))?;
            Box::pin(release_fixture(&docker, kept)).await.map_err(|error| internal(&error))
        };
        let answered = async |line: String| -> String {
            let request = match requested(&line) {
                Ok(request) => request,
                Err(refused) => return response::<()>(Err(refused), Id::Null),
            };
            let (id, params) = (request.id().into_owned(), request.params.as_deref());
            match request.method_name().parse::<AttachMethod>() {
                Ok(AttachMethod::Fixture) => response(fixed(params).await, id),
                Ok(AttachMethod::Release) => response(released(params).await, id),
                Err(FromStrError { .. }) => response::<()>(Err(ErrorCode::MethodNotFound.into()), id),
            }
        };
        let (mut answers, mut open) = (FuturesUnordered::new(), true);
        while open || !answers.is_empty() {
            tokio::select! {
                line = lines.next(), if open => match line.map(|read| read.map_err(refusal)) {
                    None => open = false,
                    Some(Ok(line)) => answers.push(answered(line)),
                    Some(Err(Ok(code))) => {
                        lines = Framed::from_parts(lines.into_parts());
                        relayed(lines.send(response::<()>(Err(code.into()), Id::Null)).await)?;
                    }
                    Some(Err(Err(error))) => return Err(relaying(error)),
                },
                Some(written) = answers.next() => relayed(lines.send(written).await)?,
                Some(_) | None = session.next() => return Err(DeploymentError::Closed { exchange: Exchange::Hold }.into()),
            }
        }
        Ok(())
    });
    runtime.shutdown_background();
    outcome
}
