use core::cell::{Cell, RefCell};
use core::mem::DropGuard;
use core::num::NonZero;
use std::collections::BTreeMap;
use std::io::ErrorKind;
use std::os::unix::process::parent_id;
use std::path::Path;

use futures::StreamExt;
use futures::future::Either;
use futures::stream::{self, FuturesUnordered};
use jsonrpsee_types::{ErrorCode, ErrorObject, ErrorObjectOwned, Id};
use secrecy::ExposeSecret;
use serde_json::value::RawValue;
use sysinfo::{Pid, Process, ProcessRefreshKind, ProcessesToUpdate, System};
use tokio::sync::OnceCell;
use zirbana_docker::endpoint::local;
use zirbana_document::host::SYSTEM;
use zirbana_document::service::Request;
use zirbana_document::session::{AttachMethod, FixtureParams, FixtureResult, ReleaseParams};
use zirbana_plan::folder::EngineHome;
use zirbana_session::client::label;
use zirbana_session::protocol::{Messages, decoded, requested, response};

use super::{SessionError, SessionOperation, held, internal, runtime, settled};
use crate::error::{DeploymentError, Exchange};
use crate::fixture::{FixtureLease, source_root};
use crate::host::processors;

// --- [OPERATIONS] ----------------------------------------------------------------------

pub fn attach(home: &Path) -> Result<(), SessionError> {
    let caller = Pid::from_u32(parent_id());
    let unlisted = |pid: Pid, source| SessionError::Process { pid: pid.as_u32(), source };
    let mut system = System::new().map_err(|source| unlisted(caller, Some(source)))?;
    system.refresh_processes_specifics(ProcessesToUpdate::Some(&[caller]), false, ProcessRefreshKind::nothing());
    let runner = system.process(caller).and_then(Process::parent).ok_or_else(|| unlisted(caller, None))?;
    system.refresh_processes_specifics(ProcessesToUpdate::Some(&[caller, runner]), true, ProcessRefreshKind::nothing());
    (system.process(caller).and_then(Process::parent) == Some(runner)).ok_or_else(|| unlisted(caller, None))?;
    let start = system.process(runner).map(Process::start_time).filter(|&start| start > 0).ok_or_else(|| unlisted(runner, None))?;
    let namespace = cfg_select! {
        target_os = "linux" => Some(
            fs_err::metadata(format!("/proc/{runner}/ns/pid"))
                .map(|held| std::os::unix::fs::MetadataExt::ino(&held))
                .map_err(|source| SessionError::Io { operation: SessionOperation::Namespace, source })?,
        ),
        _ => None,
    };
    let mine = label(runner.as_u32(), start, rustix::process::getpgrp().as_raw_pid().cast_unsigned(), namespace);
    let engine = std::env::current_exe().map_err(|source| SessionError::Io { operation: SessionOperation::Engine, source })?;
    let relaying = |source| SessionError::Io { operation: SessionOperation::Relay, source };
    let (runtime, bound) = (runtime()?, processors()?);
    let outcome: Result<(), SessionError> = runtime.block_on(async {
        let mut session = held(home, &engine, &mine).await?;
        let docker =
            local(SYSTEM, EngineHome::User(home)).await.map_err(DeploymentError::from)?.ok_or_else(|| DeploymentError::from(zirbana_docker::endpoint::stopped(SYSTEM, EngineHome::User(home))))?;
        let mut stdio = Messages::new(tokio::io::join(tokio::io::stdin(), tokio::io::stdout()));
        stdio.send(session.acknowledgement()).await.map_err(relaying)?;
        let (fixtures, next, root) = (RefCell::new(BTreeMap::new()), Cell::new(NonZero::<u64>::MIN), OnceCell::new());
        let fixed = async |params: Option<&RawValue>| -> Result<FixtureResult, ErrorObjectOwned> {
            let asked = decoded::<FixtureParams>(params)?;
            let handle = next.get();
            next.set(handle.checked_add(1).ok_or_else(|| ErrorObject::owned(ErrorCode::InternalError.code(), "no fixture handles remain", None::<()>))?);
            let root = match &asked.request {
                Request::Postgres(postgres) if postgres.structure.is_some() => root.get_or_try_init(|| source_root(home)).await.map_err(|error| internal(&error))?.as_path(),
                _ => Path::new("."),
            };
            let (taken, values) = Box::pin(FixtureLease::acquire(&docker, home, &mine, root, asked, bound)).await.map_err(|error| internal(&error))?;
            fixtures.borrow_mut().insert(handle.get(), taken);
            let values = values.iter().map(|(property, value)| (*property, value.expose_secret().to_owned())).collect();
            Ok(FixtureResult { handle: handle.get(), values })
        };
        let released = async |params: Option<&RawValue>| -> Result<(), ErrorObjectOwned> {
            let ReleaseParams { handle } = decoded(params)?;
            let kept = fixtures.borrow_mut().remove(&handle).ok_or_else(|| ErrorObject::owned(ErrorCode::InvalidParams.code(), ErrorCode::InvalidParams.message(), Some("handle")))?;
            let mut recover = DropGuard::new(kept, |lease| drop(fixtures.borrow_mut().insert(handle, lease)));
            Box::pin(recover.release()).await.map(|()| drop(DropGuard::dismiss(recover))).map_err(|error| internal(&error))
        };
        let answered = async |line: String| -> String {
            let (id, parsed) = requested::<AttachMethod>(&line);
            match parsed {
                Ok((AttachMethod::Fixture, params)) => response(fixed(params.as_deref()).await, id),
                Ok((AttachMethod::Release, params)) => response(released(params.as_deref()).await, id),
                Err(refused) => response::<()>(Err(refused), id),
            }
        };
        let answered = async {
            let mut answers = FuturesUnordered::new();
            let (mut reading, mut closed) = (true, None);
            while reading || !answers.is_empty() {
                let event = tokio::select! {
                    line = stdio.receive(), if reading && answers.len() < bound.get() => Either::Left(line),
                    Some(written) = answers.next() => Either::Right(written),
                    source = session.closed(), if reading => {
                        reading = false;
                        closed = Some(Err(DeploymentError::Session { exchange: Exchange::Hold, source }.into()));
                        continue;
                    },
                };
                let answer = match event {
                    Either::Left(Ok(None)) => {
                        reading = false;
                        None
                    }
                    Either::Left(Ok(Some(Ok(line)))) => {
                        answers.push(answered(line));
                        None
                    }
                    Either::Left(Ok(Some(Err(code)))) => Some(response::<()>(Err(code.into()), Id::Null)),
                    Either::Left(Err(error)) => {
                        reading = false;
                        closed = Some(Err(relaying(error)));
                        None
                    }
                    Either::Right(written) => Some(written),
                };
                match (answer, closed.is_none()) {
                    (Some(answer), true) => match stdio.send(&answer).await.map_err(relaying) {
                        Ok(()) => (),
                        Err(SessionError::Io { source, .. }) if source.kind() == ErrorKind::BrokenPipe => {
                            reading = false;
                            closed = Some(Ok(()));
                        }
                        Err(error) => {
                            reading = false;
                            closed = Some(Err(error));
                        }
                    },
                    _ => (),
                }
            }
            closed.unwrap_or(Ok(()))
        }
        .await;
        let released = stream::iter(fixtures.into_inner().into_values())
            .map(async |mut fixture| fixture.release().await)
            .buffer_unordered(bound.get())
            .filter_map(async |result| result.err())
            .collect::<Vec<_>>()
            .await;
        settled(answered, released)
    });
    runtime.shutdown_background();
    outcome
}
