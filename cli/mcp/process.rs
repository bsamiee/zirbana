use std::collections::VecDeque;
use std::error::Report;
use std::io;
use std::os::unix::process::ExitStatusExt;
use std::path::Path;
use std::process::Stdio;

use rmcp::ErrorData;
use rmcp::model::CallToolResult;
use rmcp::transport::async_rw::DEFAULT_MAX_LINE_LENGTH;
use rustix::io::Errno;
use rustix::process::{Pid, Signal, kill_process_group};
use schemars::JsonSchema;
use serde::Serialize;
use serde_json::Value;
use tokio::io::{AsyncBufReadExt, AsyncRead, AsyncWriteExt, BufReader};
use tokio::process::{ChildStdin, Command};
use tokio::time::{sleep, timeout};
use tokio_util::sync::CancellationToken;
use zirbana_document::process::Stop;

use super::arguments::Invocation;

#[derive(Debug, Default, Serialize, JsonSchema)]
#[serde(rename_all = "camelCase")]
struct Output {
    value: Value,
    omitted_bytes: usize,
    error: Option<String>,
}

#[derive(Debug, Default, Serialize, JsonSchema)]
#[serde(rename_all = "camelCase")]
pub(super) struct Execution {
    exit_code: Option<i32>,
    signal: Option<i32>,
    stdout: Output,
    stderr: Output,
    input_error: Option<String>,
    wait_error: Option<String>,
    interruption: Option<Interrupted>,
}

#[derive(Debug, Clone, Copy, Serialize, JsonSchema)]
#[serde(rename_all = "snake_case")]
enum Interrupted { Cancelled, Deadline }

impl Execution {
    pub(super) fn tool_result(self) -> Result<CallToolResult, ErrorData> {
        let success = self.exit_code == Some(0) && self.interruption.is_none() && self.wait_error.is_none()
            && self.input_error.is_none() && self.stdout.error.is_none() && self.stderr.error.is_none();
        let value = serde_json::to_value(self).map_err(internal)?;
        Ok(match success {
            true => CallToolResult::structured(value),
            false => CallToolResult::structured_error(value),
        })
    }
}

async fn output(reader: impl AsyncRead + Unpin, exited: &CancellationToken, group: Pid, structured: bool) -> Output {
    let mut reader = BufReader::new(reader);
    let mut first = Vec::new();
    let mut tail = VecDeque::new();
    let mut omitted = 0usize;
    let escaped = r"\u0000".len() + r"\\u0000".len();
    let limit = DEFAULT_MAX_LINE_LENGTH / (4 * escaped).next_power_of_two();
    let mut end = core::pin::pin!(async {
        exited.cancelled().await;
        sleep(Stop::within().into()).await;
    });
    let error = loop {
        let next = tokio::select! {
            biased;
            () = &mut end => {
                let error = kill(group, Signal::KILL).err();
                break Some(error.map_or_else(
                    || "output stayed open after the command exited".to_owned(),
                    |error| format!("output stayed open and the process group could not be stopped: {error}"),
                ));
            },
            chunk = reader.fill_buf() => chunk,
        };
        match next {
            Ok([]) => break None,
            Err(error) => break Some(Report::new(error).to_string()),
            Ok(bytes) => {
                let size = bytes.len();
                let (prefix, rest) = bytes.split_at(size.min(limit - first.len()));
                first.extend_from_slice(prefix);
                tail.extend(rest);
                let discard = tail.len().saturating_sub(limit);
                omitted = omitted.saturating_add(discard);
                drop(tail.drain(..discard));
                reader.consume(size);
            }
        }
    };
    let value = match omitted {
        0 => {
            first.extend(tail);
            let documents = structured
                .then(|| serde_json::Deserializer::from_slice(&first).into_iter::<Value>().collect::<Result<Vec<_>, _>>().ok())
                .flatten().unwrap_or_default();
            match documents.len() {
                0 => Value::String(String::from_utf8_lossy(&first).into_owned()),
                1 => documents.into_iter().next().unwrap_or_default(),
                _ => Value::Array(documents),
            }
        }
        _ => serde_json::json!({
            "first": String::from_utf8_lossy(&first),
            "last": String::from_utf8_lossy(tail.make_contiguous()),
        }),
    };
    Output { value, omitted_bytes: omitted, error }
}

pub(super) async fn run(executable: &Path, directory: &Path, invocation: Invocation, cancelled: CancellationToken, stopped: CancellationToken) -> Result<Execution, ErrorData> {
    let Invocation { argv, input, within, structured } = invocation;
    let due = async { match within {
        Some(within) => sleep(within).await,
        None => core::future::pending().await,
    } };
    let interrupt = async {
        tokio::select! {
            () = cancelled.cancelled() => Interrupted::Cancelled,
            () = stopped.cancelled() => Interrupted::Cancelled,
            () = due => Interrupted::Deadline,
        }
    };
    let mut interrupt = core::pin::pin!(interrupt);
    let mut child = tokio::select! {
        biased;
        interruption = &mut interrupt => return Ok(Execution { interruption: Some(interruption), ..Execution::default() }),
        started = async {
            let stdin = input.as_ref().map_or_else(Stdio::null, |_| Stdio::piped());
            Command::new(executable).current_dir(directory).args(argv).process_group(0).kill_on_drop(true)
                .stdin(stdin).stdout(Stdio::piped()).stderr(Stdio::piped()).spawn()
        } => started.map_err(internal)?,
    };
    let group = child.id().and_then(|pid| pid.try_into().ok()).and_then(Pid::from_raw)
        .ok_or_else(|| internal("the command has no process group"))?;
    let stdout = child.stdout.take().ok_or_else(|| internal("stdout was not piped"))?;
    let stderr = child.stderr.take().ok_or_else(|| internal("stderr was not piped"))?;
    let stdin = child.stdin.take();
    let exited = CancellationToken::new();
    let mut completion = core::pin::pin!(async {
        tokio::join!(
            async {
                let _exited = exited.drop_guard_ref();
                child.wait().await
            },
            output(stdout, &exited, group, structured),
            output(stderr, &exited, group, false),
            feed(stdin.zip(input), &exited),
        )
    });
    let ((status, stdout, stderr, input), interruption, stop_error) = tokio::select! {
        biased;
        completed = &mut completion => (completed, None, None),
        reason = &mut interrupt => {
            let term = kill(group, Signal::TERM);
            let completed = match timeout(Stop::within().into(), &mut completion).await {
                Ok(completed) => completed,
                Err(_) => {
                    kill(group, Signal::KILL).map_err(internal)?;
                    completion.await
                }
            };
            (completed, Some(reason), term.err())
        }
    };
    let (exit_code, signal, wait_error) = match status {
        Ok(status) => (status.code(), status.signal(), None),
        Err(error) => (None, None, Some(Report::new(error).to_string())),
    };
    let wait_error = wait_error.or_else(|| stop_error.map(|error| Report::new(error).to_string()));
    let input_error = input.err().map(|error| Report::new(error).to_string());
    Ok(Execution { exit_code, signal, stdout, stderr, input_error, wait_error, interruption })
}

async fn feed(input: Option<(ChildStdin, String)>, exited: &CancellationToken) -> io::Result<()> {
    let Some((mut pipe, input)) = input else { return Ok(()) };
    let mut pending = input.as_bytes();
    tokio::select! {
        biased;
        status = async { pipe.write_all_buf(&mut pending).await?; pipe.shutdown().await } => status,
        () = exited.cancelled() => match pending {
            [] => Ok(()),
            _ => Err(io::Error::new(io::ErrorKind::BrokenPipe, format!("{} input bytes remained after the command exited", pending.len()))),
        },
    }
}

fn kill(group: Pid, signal: Signal) -> io::Result<()> {
    match kill_process_group(group, signal) {
        Ok(()) | Err(Errno::SRCH) => Ok(()),
        Err(error) => Err(error.into()),
    }
}

pub(super) fn internal(error: impl core::fmt::Display) -> ErrorData { ErrorData::internal_error(error.to_string(), None) }
