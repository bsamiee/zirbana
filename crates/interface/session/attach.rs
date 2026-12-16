use core::cell::{Cell, OnceCell, RefCell};
use std::collections::BTreeMap;
use std::os::unix::process::parent_id;
use std::path::Path;

use futures::future::Either;
use futures::stream::{self, FuturesUnordered};
use futures::{SinkExt as _, StreamExt as _, TryStreamExt as _};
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
use crate::{Operation, SessionError, decoded, internal, refusal, requested, response, runtime};

// --- [OPERATIONS] ----------------------------------------------------------------------

pub fn attach(home: &Path) -> Result<(), SessionError> {
    let caller = Pid::from_u32(parent_id());
    let unlisted = |pid: Pid, source| SessionError::Process { pid: pid.as_u32(), source };
    let mut system = System::new().map_err(|source| unlisted(caller, Some(source)))?;
    system.refresh_processes_specifics(ProcessesToUpdate::Some(&[caller]), false, ProcessRefreshKind::nothing());
    let runner = system.process(caller).and_then(Process::parent).ok_or_else(|| unlisted(caller, None))?;
    system.refresh_processes_specifics(ProcessesToUpdate::Some(&[runner]), false, ProcessRefreshKind::nothing());
    let start = system.process(runner).map(Process::start_time).filter(|&start| start > 0).ok_or_else(|| unlisted(runner, None))?;
    let namespace = cfg_select! {
        target_os = "linux" =>
            Some(fs_err::metadata("/proc/self/ns/pid").map(|held| std::os::unix::fs::MetadataExt::ino(&held)).map_err(|source| SessionError::Io { operation: Operation::Namespace, source })?),
        _ => None,
    };
    let mine = label(runner.as_u32(), start, rustix::process::getpgrp().as_raw_pid().cast_unsigned(), namespace);
    let relaying = |source| SessionError::Io { operation: Operation::Relay, source };
    let relayed = |sent: Result<(), LinesCodecError>| match sent {
        Ok(()) => Ok(()),
        Err(LinesCodecError::Io(source)) => unread(Err(source)).map_err(relaying),
        Err(refused @ LinesCodecError::MaxLineLengthExceeded) => Err(DeploymentError::Line(refused).into()),
    };
    let (runtime, bound) = (runtime()?, processors()?);
    let outcome: Result<(), SessionError> = runtime.block_on(async {
        let (connection, hold) = held(home, &mine).await?;
        let docker = local(SYSTEM, EngineHome::User(home))
            .await
            .map_err(DeploymentError::from)?
            .ok_or_else(|| DeploymentError::from(DockerError::Stopped { socket: endpoint(SYSTEM, EngineHome::User(home)) }))?;
        let mut stdio = Framed::new(tokio::io::join(tokio::io::stdin(), tokio::io::stdout()), codec());
        relayed(stdio.send(hold).await)?;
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
            let (id, parsed) = requested::<AttachMethod>(&line);
            match parsed {
                Ok((AttachMethod::Fixture, params)) => response(fixed(params.as_deref()).await, id),
                Ok((AttachMethod::Release, params)) => response(released(params.as_deref()).await, id),
                Err(refused) => response::<()>(Err(refused), id),
            }
        };
        let relay = stream::try_unfold((stdio, connection, FuturesUnordered::new(), true), async |(mut lines, mut session, mut answers, open)| {
            let event = tokio::select! {
                line = lines.next(), if open => Ok(Either::Left(line.transpose().map_err(refusal))),
                Some(written) = answers.next() => Ok(Either::Right(written)),
                Some(_) | None = session.next() => Err(DeploymentError::Closed { exchange: Exchange::Hold }),
            }?;
            let (lines, open) = match event {
                Either::Left(Ok(None)) => Ok((lines, false)),
                Either::Left(Ok(Some(line))) => {
                    answers.push(answered(line));
                    Ok((lines, true))
                }
                Either::Left(Err(Ok(code))) => {
                    let mut resumed = Framed::from_parts(lines.into_parts());
                    relayed(resumed.send(response::<()>(Err(code.into()), Id::Null)).await)?;
                    Ok((resumed, true))
                }
                Either::Left(Err(Err(error))) => Err(relaying(error)),
                Either::Right(written) => {
                    relayed(lines.send(written).await)?;
                    Ok((lines, open))
                }
            }?;
            Ok((open || !answers.is_empty()).then_some(((), (lines, session, answers, open))))
        });
        relay.try_collect().await
    });
    runtime.shutdown_background();
    outcome
}
