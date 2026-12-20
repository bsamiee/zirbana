use core::pin::Pin;
use core::task::{Context, Poll};
use std::collections::VecDeque;
use std::io;

use rmcp::transport::async_rw::DEFAULT_MAX_LINE_LENGTH;
use schemars::JsonSchema;
use serde::Serialize;
use serde_json::{Value, json};
use tokio::io::AsyncWrite;
use tokio::process::Command;
use tokio::time::sleep;
use tokio_util::sync::CancellationToken;
use zirbana_deployment::Cancel;
use zirbana_deployment::host::{Host, STARTED};
use zirbana_document::process::Stop;
use zirbana_document::wire::read;
use zirbana_terminal::process::{CapturedExit, Group};

#[derive(Debug, Serialize, JsonSchema)]
#[serde(rename_all = "camelCase")]
pub(super) struct Output {
    value: Value,
    omitted_bytes: usize,
    error: Option<String>,
}

#[derive(Debug, Serialize, JsonSchema)]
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
pub(super) enum Interrupted {
    Cancelled,
    Deadline,
    Signal,
}

impl From<Cancel> for Interrupted {
    fn from(cancel: Cancel) -> Self {
        match cancel {
            Cancel::Requested => Self::Cancelled,
            Cancel::Timeout(_) => Self::Deadline,
            Cancel::Signal(_) => Self::Signal,
        }
    }
}

impl Execution {
    pub(super) fn captured<I: Into<Interrupted>>(exit: CapturedExit<I>, stdout: Capture, stderr: Capture, structured: bool) -> Self {
        let error = |source: io::Error| source.to_string();
        Self {
            exit_code: exit.code,
            signal: exit.signal,
            stdout: stdout.finish(structured, exit.stdout_error.map(error)),
            stderr: stderr.finish(false, exit.stderr_error.map(error)),
            input_error: exit.input_error.map(error),
            wait_error: exit.wait_error.map(error),
            interruption: exit.interruption.map(Into::into),
        }
    }

    pub(super) const fn cancelled(&self) -> bool { matches!(self.interruption, Some(Interrupted::Cancelled)) }

    pub(super) fn partial(&self) -> bool {
        self.exit_code != Some(0) || self.interruption.is_some() || self.wait_error.is_some() || self.input_error.is_some() || self.stdout.error.is_some() || self.stderr.error.is_some()
    }
}

#[derive(Default)]
pub(super) struct Capture {
    head: Vec<u8>,
    tail: VecDeque<u8>,
    omitted: usize,
}

impl Capture {
    fn push(&mut self, bytes: &[u8]) {
        const ESCAPED: usize = r"\u0000".len() + r"\\u0000".len();
        const LIMIT: usize = DEFAULT_MAX_LINE_LENGTH / (4 * ESCAPED).next_power_of_two();
        let (prefix, rest) = bytes.split_at(bytes.len().min(LIMIT - self.head.len()));
        self.head.extend_from_slice(prefix);
        let discard = (self.tail.len() + rest.len()).saturating_sub(LIMIT);
        let dropped = discard.min(self.tail.len());
        self.omitted = self.omitted.saturating_add(discard);
        drop(self.tail.drain(..dropped));
        self.tail.extend(rest.iter().skip(discard - dropped));
    }

    pub(super) fn finish(mut self, structured: bool, error: Option<String>) -> Output {
        let value = match self.omitted {
            0 => {
                self.head.extend(self.tail);
                match structured.then(|| self.head.split(|byte| *byte == b'\n').filter(|line| !line.is_empty()).map(read::<Value>).collect::<Result<Vec<_>, _>>().ok()).flatten() {
                    Some(mut documents) if documents.len() == 1 => documents.pop().unwrap_or_default(),
                    Some(documents) if !documents.is_empty() => Value::Array(documents),
                    _ => Value::String(String::from_utf8_lossy(&self.head).into_owned()),
                }
            }
            _ => {
                let clipped = self.head.utf8_chunks().last().map_or(0, |chunk| match core::str::from_utf8(chunk.invalid()) {
                    Err(incomplete) if incomplete.error_len().is_none() => chunk.invalid().len(),
                    _ => 0,
                });
                self.omitted = self.omitted.saturating_add(clipped);
                let first = self.head.get(..self.head.len() - clipped).unwrap_or_default();
                let last = self.tail.make_contiguous();
                let start = last.iter().take(3).take_while(|&&byte| byte & 0xC0 == 0x80).count();
                self.omitted = self.omitted.saturating_add(start);
                json!({ "first": String::from_utf8_lossy(first), "last": String::from_utf8_lossy(last.get(start..).unwrap_or_default()) })
            }
        };
        Output { value, omitted_bytes: self.omitted, error }
    }
}

impl AsyncWrite for Capture {
    fn poll_write(mut self: Pin<&mut Self>, _: &mut Context<'_>, bytes: &[u8]) -> Poll<io::Result<usize>> {
        self.push(bytes);
        Poll::Ready(Ok(bytes.len()))
    }

    fn poll_flush(self: Pin<&mut Self>, _: &mut Context<'_>) -> Poll<io::Result<()>> { Poll::Ready(Ok(())) }
    fn poll_shutdown(self: Pin<&mut Self>, _: &mut Context<'_>) -> Poll<io::Result<()>> { Poll::Ready(Ok(())) }
}

pub(super) async fn attach(host: &Host, input: Option<String>, within: Option<core::time::Duration>, cancelled: CancellationToken) -> io::Result<Execution> {
    let stop = async {
        tokio::select! {
            () = cancelled.cancelled() => Interrupted::Cancelled,
            () = async { match within { Some(within) => sleep(within).await, None => core::future::pending().await } } => Interrupted::Deadline,
        }
    };
    let (mut stdout, mut stderr) = (Capture::default(), Capture::default());
    let command = &mut Command::new(&host.engine);
    command
        .current_dir(&host.root)
        .env("ZIRBANA_DIR", &host.root)
        .env("HOME", &host.home)
        .env("PATH", &host.path)
        .env(STARTED, host.started.to_string())
        .env_remove("ZIRBANA_LOG")
        .args(["session", "attach"]);
    let outcome = Group::capture(command, input.as_deref().map(str::as_bytes), (&mut stdout, &mut stderr), Stop::within().into(), stop).await?;
    Ok(Execution::captured(outcome, stdout, stderr, true))
}
