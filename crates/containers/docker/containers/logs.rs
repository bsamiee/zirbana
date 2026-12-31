use core::{future::ready, num::NonZero, time::Duration};

use bollard::{container::LogOutput, errors::Error, query_parameters::LogsOptions};
use bstr::ByteSlice;
use futures::{StreamExt, TryStreamExt, stream, stream::BoxStream};
use jiff::Timestamp;
use zirbana_terminal::console::OutputStream;
use zirbana_terminal::logs::{Log, Opening};

use crate::client::{Docker, within};
use crate::errors::DockerError;
use crate::output::{LineBuffer, capture};

// --- [TYPES] ---------------------------------------------------------------------------

struct ContainerLog {
    docker: Docker,
    container: String,
    is_reached: bool,
}

impl Log for ContainerLog {
    type Error = DockerError;

    async fn open(&mut self, opening: Opening, Selection { since, until, tail, follow }: Selection) -> Result<Option<BoxStream<'static, Result<Line, DockerError>>>, DockerError> {
        let current = self.docker.container(&self.container).await?;
        self.is_reached = true;
        if opening == Opening::Ended && !(follow && current.is_some_and(|current| current.is_active())) {
            return Ok(None);
        }
        let seconds = |at: Timestamp| i32::try_from(at.as_second().max(0)).unwrap_or(i32::MAX);
        let options = LogsOptions {
            stdout: true,
            stderr: true,
            timestamps: true,
            follow,
            since: since.map_or_default(seconds),
            until: until.map_or_default(|until| seconds(until).saturating_add(1)),
            tail: tail.map_or_else(|| LogsOptions::default().tail, |lines| lines.to_string()),
        };
        Ok(Some(records(self.docker.api().logs(&self.container, Some(options)), self.container.clone())))
    }

    fn is_lost(&self, failure: &DockerError) -> bool { self.is_reached && failure.is_disconnected() }
}

// --- [OPERATIONS] ----------------------------------------------------------------------

impl Docker {
    pub fn logs(&self, container: &str, selection: Selection) -> impl futures::Stream<Item = Result<Line, DockerError>> + Send + use<> {
        selection.read(ContainerLog { docker: self.clone(), container: container.to_owned(), is_reached: false })
    }

    pub async fn tail_logs(&self, container: &str, lines: usize, limit: Duration) -> Result<String, DockerError> {
        const HALF_A_LINE: usize = 1 << 9;
        let options = LogsOptions { stderr: true, stdout: true, tail: lines.to_string(), ..LogsOptions::default() };
        let each_end = NonZero::<usize>::MIN.saturating_add(lines.saturating_mul(HALF_A_LINE));
        let printed = within(limit, container, capture(self.api().logs(container, Some(options)), each_end)).await?;
        Ok(printed.trim_end().to_owned())
    }
}

fn records(frames: impl futures::Stream<Item = Result<LogOutput, Error>> + Send + 'static, container: String) -> BoxStream<'static, Result<Line, DockerError>> {
    let mut terminal = LineBuffer::default();
    let subject = container.clone();
    let frames = frames.map_err(move |source| DockerError::operation("read the output of container", &subject)(source)).map_ok(Some).chain(stream::once(ready(Ok(None))));
    let read = frames.map_ok(move |frame| {
        let records = match frame {
            Some(LogOutput::StdOut { message }) => vec![record(&container, OutputStream::Stdout, &message)],
            Some(LogOutput::StdErr { message }) => vec![record(&container, OutputStream::Stderr, &message)],
            Some(LogOutput::Console { message }) => terminal.push(&message).iter().map(|line| terminal_line(&container, line)).collect(),
            Some(LogOutput::StdIn { .. }) => Vec::new(),
            None => terminal.finish().iter().map(|line| terminal_line(&container, line)).collect(),
        };
        stream::iter(records)
    });
    read.try_flatten().boxed()
}

fn record(container: &str, stream: OutputStream, record: &[u8]) -> Result<Line, DockerError> {
    let (stamp, bytes) = record.split_at(record.find_byte(b' ').map_or(record.len(), |space| space + 1));
    let stamp = stamp.to_str_lossy();
    let at = stamp.trim_end().parse().map_err(|source| DockerError::malformed(format!("time `{stamp}` in the log of container {container}"), source))?;
    Ok(Line { at, stream, bytes: bytes.to_vec() })
}

fn terminal_line(container: &str, line: &[u8]) -> Result<Line, DockerError> {
    let first = record(container, OutputStream::Stdout, line)?;
    let (stamp, _) = line.split_at(line.len() - first.bytes.len());
    Ok(Line { bytes: line.replace(stamp, ""), ..first })
}

// --- [EXPORTS] -------------------------------------------------------------------------

pub use zirbana_terminal::logs::{Line, Selection};
