use core::future::{pending, ready};
use core::num::NonZero;
use core::ops::ControlFlow;
use core::pin::{Pin, pin};
use core::{iter, mem, time::Duration};
use std::collections::{BTreeMap, BTreeSet};
use std::error::Report;
use std::io::{self, ErrorKind};

use futures::future::{Either, OptionFuture};
use futures::stream::{self, BoxStream, StreamExt, TryStreamExt};
use futures::{AsyncBufRead, AsyncBufReadExt, FutureExt, SinkExt, Stream, TryFutureExt};
use jiff::Timestamp;
use k8s_openapi::api::core::v1::Pod;
use kube::ResourceExt;
use kube::api::{AttachParams, AttachedProcess, ListParams, LogParams, TerminalSize};
use kube::core::Selector;
use kube::runtime::{WatchStreamExt, watcher};
use tokio::io::{AsyncRead, AsyncReadExt, AsyncWrite, AsyncWriteExt, SimplexStream, WriteHalf, join, split};
use tokio::time::{sleep, timeout};
use tokio_util::bytes::Bytes;
use tokio_util::io::{ReaderStream, StreamReader};
use tokio_util::sync::CancellationToken;
use zirbana_terminal::capture::Capture;
use zirbana_terminal::console::{Console, OutputStreams};
use zirbana_terminal::process::{CommandOutput, ExitStatus};
use zirbana_terminal::raw_mode::Terminal;

use crate::client::Namespace;
use crate::errors::KubernetesError;

// --- [VALUES] --------------------------------------------------------------------------

const BUFFER: usize = 1 << 16;

// --- [TYPES] ---------------------------------------------------------------------------

// --- [LOGS]

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Line {
    pub pod: String,
    pub container: String,
    pub at: Timestamp,
    pub bytes: Vec<u8>,
}

#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct Selection {
    pub since: Option<Timestamp> = None,
    pub until: Option<Timestamp> = None,
    pub tail: Option<usize> = None,
    pub follow: bool = false,
}

impl Selection {
    fn left(&self) -> Option<Duration> { self.until.map(|until| Duration::try_from(until.duration_since(Timestamp::now())).unwrap_or_default()) }
}

struct Instance {
    id: String,
    is_previous: bool,
}

struct Log {
    instance: String,
    after: Option<Timestamp>,
    output: Pin<Box<dyn AsyncBufRead + Send>>,
}

struct Reader {
    namespace: Namespace,
    uid: String,
    pod: String,
    container: String,
    selection: Selection,
    latest: Option<Timestamp>,
    read: Option<String>,
}

impl Reader {
    const PAUSE: Duration = Duration::from_secs(1);

    async fn next((mut reader, mut log): (Self, Option<Log>)) -> Result<Option<(Line, (Self, Option<Log>))>, KubernetesError> {
        loop {
            let Some(Log { instance, after, output }) = &mut log else {
                let Some(instance) = reader.unread().await? else { return Ok(None) };
                log = reader.open(instance).await?;
                continue;
            };
            let mut record = Vec::new();
            match output.read_until(b'\n', &mut record).await {
                Ok(0) => {
                    reader.read = Some(mem::take(instance));
                    log = None;
                }
                Ok(_) => {
                    let (at, bytes) = stamped(&record, reader.latest);
                    let is_repeated = after.is_some_and(|after| at <= after) || reader.selection.since.is_some_and(|since| at < since);
                    reader.latest = reader.latest.max(Some(at));
                    if reader.selection.until.is_some_and(|until| at > until) {
                        return Ok(None);
                    }
                    if !is_repeated {
                        return Ok(Some((Line { pod: reader.pod.clone(), container: reader.container.clone(), at, bytes: bytes.to_vec() }, (reader, log))));
                    }
                }
                Err(failure) => {
                    reader.interrupted(kube::Error::ReadEvents(failure).into()).await?;
                    log = None;
                }
            }
        }
    }

    async fn unread(&self) -> Result<Option<Instance>, KubernetesError> {
        let next = |pod: Option<Pod>| self.instance(pod.filter(|pod| pod.metadata.uid.as_ref() == Some(&self.uid)).as_ref());
        if self.selection.follow {
            self.namespace.settle(&self.pod, None, |pod| next(pod).map_break(Ok).map_continue(|()| "its container has not started".to_owned())).await
        } else {
            Ok(next(self.namespace.objects().get_opt(&self.pod).await?).break_value().flatten())
        }
    }

    fn instance(&self, pod: Option<&Pod>) -> ControlFlow<Option<Instance>> {
        let Some(status) = pod.and_then(|pod| pod.status.as_ref()) else { return ControlFlow::Break(None) };
        let mut containers = iter::chain(&status.init_container_statuses, &status.container_statuses).flatten();
        let observed = containers.find(|observed| observed.name == self.container);
        let state = observed.and_then(|observed| observed.state.as_ref());
        let goes_on = self.selection.follow && state.is_some_and(|state| state.running.is_some());
        let previous = observed.and_then(|observed| observed.last_state.as_ref()?.terminated.as_ref()?.container_id.clone());
        let current = observed.filter(|_| state.is_some_and(|state| state.waiting.is_none())).and_then(|observed| observed.container_id.clone());
        let instances = iter::chain(previous.map(|id| Instance { id, is_previous: true }), current.map(|id| Instance { id, is_previous: false })).collect::<Vec<_>>();
        let unread = match (&self.read, self.selection.tail) {
            (Some(read), _) => instances.iter().position(|instance| instance.id == *read).map_or(0, |last| last + 1),
            (None, Some(_)) => instances.len().saturating_sub(1),
            (None, None) => 0,
        };
        let next = unread.min(instances.len().saturating_sub(usize::from(goes_on)));
        match (instances.into_iter().nth(next), status.phase.as_deref()) {
            (Some(instance), _) => ControlFlow::Break(Some(instance)),
            (None, Some("Succeeded" | "Failed")) => ControlFlow::Break(None),
            (None, _) => ControlFlow::Continue(()),
        }
    }

    async fn open(&mut self, Instance { id, is_previous }: Instance) -> Result<Option<Log>, KubernetesError> {
        OptionFuture::from((self.read.as_ref() == Some(&id)).then(|| sleep(Self::PAUSE))).await;
        let since = self.latest.or(self.selection.since);
        let params = LogParams {
            container: Some(self.container.clone()),
            follow: self.selection.follow && !is_previous,
            previous: is_previous,
            since_time: since.and_then(|since| k8s_openapi::jiff::Timestamp::new(since.as_second(), since.subsec_nanosecond()).ok()),
            tail_lines: self.selection.tail.filter(|_| self.latest.is_none()).map(|lines| i64::try_from(lines).unwrap_or(i64::MAX)),
            timestamps: true,
            ..LogParams::default()
        };
        match self.namespace.objects::<Pod>().log_stream(&self.pod, &params).await.map_err(KubernetesError::from) {
            Ok(output) => return Ok(Some(Log { instance: id, after: self.latest, output: Box::pin(output) })),
            Err(failure) if matches!(failure.kind(), ErrorKind::NotFound | ErrorKind::InvalidInput) => self.read = Some(id),
            Err(failure) => self.interrupted(failure).await?,
        }
        Ok(None)
    }

    async fn interrupted(&self, failure: KubernetesError) -> Result<(), KubernetesError> {
        let Self { pod, container, selection, .. } = self;
        if !selection.follow || !failure.is_transient() {
            return Err(KubernetesError::Log { pod: pod.clone(), container: container.clone(), source: Box::new(failure) });
        }
        tracing::debug!(error = %Report::new(failure), pod, container, "lost the output of a container, reading on");
        sleep(Self::PAUSE).await;
        Ok(())
    }
}

// --- [COMMANDS]

#[derive(Debug, Clone, Copy)]
pub struct Limits {
    pub within: Duration = Duration::from_mins(2),
    pub bytes: usize = 16 * 1024 * 1024,
}

// --- [OPERATIONS] ----------------------------------------------------------------------

// --- [LOGS]

impl Namespace {
    pub fn logs(&self, labels: &BTreeMap<String, String>, selection: Selection) -> impl Stream<Item = Result<Line, KubernetesError>> + Send + use<> {
        let selection = Selection { follow: selection.follow && selection.left() != Some(Duration::ZERO), ..selection };
        let selector = self.owner.labels().into_iter().chain(labels.clone()).collect::<Selector>();
        let pods = if selection.follow { self.changes(&selector).boxed() } else { self.listed(&selector).boxed() };
        self.lines(pods, selection)
    }

    pub fn pod_logs(&self, pod: &str, selection: Selection) -> impl Stream<Item = Result<Line, KubernetesError>> + Send + use<> {
        let (api, name) = (self.objects::<Pod>(), pod.to_owned());
        let reading = async move { Ok::<_, KubernetesError>(stream::iter(api.get_opt(&name).await?).map(Ok::<_, KubernetesError>)) };
        self.lines(reading.try_flatten_stream().boxed(), selection)
    }

    fn lines(&self, pods: BoxStream<'static, Result<Pod, KubernetesError>>, selection: Selection) -> impl Stream<Item = Result<Line, KubernetesError>> + Send + use<> {
        let left = selection.left();
        let selection = Selection { follow: selection.follow && left != Some(Duration::ZERO), ..selection };
        let expiring = async move {
            match left.filter(|_| selection.follow) {
                Some(left) => sleep(left).await,
                None => pending().await,
            }
        };
        let namespace = self.clone();
        let mut known = BTreeSet::new();
        let readers = pods.map_ok(move |pod| {
            let uid = pod.uid().unwrap_or_default();
            let containers = pod.spec.iter().flat_map(|spec| iter::chain(spec.init_containers.iter().flatten(), &spec.containers)).filter(|_| !known.contains(&uid));
            let readers = containers.map(|container| {
                let reader = Reader { namespace: namespace.clone(), uid: uid.clone(), pod: pod.name_any(), container: container.name.clone(), selection, latest: None, read: None };
                Ok::<_, KubernetesError>(stream::try_unfold((reader, None), Reader::next).boxed())
            });
            let readers = stream::iter(readers.collect::<Vec<_>>());
            known.insert(uid);
            readers
        });
        readers.try_flatten().try_flatten_unordered(None).take_until(expiring)
    }

    fn listed(&self, selector: &Selector) -> impl Stream<Item = Result<Pod, KubernetesError>> + Send + use<> {
        let (api, params) = (self.objects::<Pod>(), ListParams::default().labels_from(selector));
        let listing = async move { Ok::<_, KubernetesError>(stream::iter(api.list(&params).await?.items).map(Ok::<_, KubernetesError>)) };
        listing.try_flatten_stream()
    }

    fn changes(&self, selector: &Selector) -> impl Stream<Item = Result<Pod, KubernetesError>> + Send + use<> {
        let pods = watcher(self.objects::<Pod>(), watcher::Config::default().labels_from(selector));
        pods.default_backoff().applied_objects().filter_map(|pod| {
            ready(match pod.map_err(KubernetesError::from) {
                Err(failure) if failure.is_transient() => {
                    tracing::debug!(error = %Report::new(failure), "lost the watch on pods, starting it again");
                    None
                }
                pod => Some(pod),
            })
        })
    }
}

fn stamped(record: &[u8], latest: Option<Timestamp>) -> (Timestamp, &[u8]) {
    let (stamp, bytes) = record.split_at(record.iter().position(|&byte| byte == b' ').map_or(0, |space| space + 1));
    let at = str::from_utf8(stamp).ok().and_then(|stamp| stamp.trim_end().parse().ok());
    at.map_or_else(|| (latest.unwrap_or_else(Timestamp::now), record), |at| (at, bytes))
}

// --- [COMMANDS]

impl Namespace {
    pub async fn capture(&self, pod: &str, container: Option<&str>, command: &[String], stdin: Option<&[u8]>, limits: Limits) -> Result<CommandOutput, KubernetesError> {
        let capturing = async {
            let mut attached = self.exec(pod, container, command, AttachParams::default().stdin(stdin.is_some())).await?;
            let input = attached.stdin().zip(stdin);
            let writing = async {
                if let Some((mut input, bytes)) = input {
                    let written = input.write_all(bytes).await.and(input.shutdown().await);
                    written.unwrap_or_else(|error| tracing::debug!(error = %Report::new(error), pod, "a command did not take all of its input"));
                }
                pending().await
            };
            let (mut stdout, mut stderr) = (Vec::new(), Capture::default());
            let reading = frames(&mut attached).try_for_each(|frame| {
                ready(match frame {
                    Either::Left(bytes) if bytes.len() > limits.bytes - stdout.len() => Err(KubernetesError::OutputLimit { pod: pod.to_owned(), limit: limits.bytes }),
                    Either::Left(bytes) => {
                        stdout.extend_from_slice(&bytes);
                        Ok(())
                    }
                    Either::Right(bytes) => {
                        stderr.push(&bytes);
                        Ok(())
                    }
                })
            });
            tokio::select! {
                biased;
                read = reading => read,
                unread = writing => unread,
            }?;
            Ok(CommandOutput { status: exit_status(pod, attached).await?, stdout, stderr: stderr.finish().into() })
        };
        timeout(limits.within, Box::pin(capturing)).await.map_err(|source| KubernetesError::TimedOut { subject: format!("a command in pod `{pod}`"), source })?
    }

    pub async fn interact(
        &self,
        pod: &str,
        container: Option<&str>,
        command: &[String],
        console: Console<impl AsyncRead, impl AsyncWrite + Unpin, impl AsyncWrite + Unpin>,
    ) -> Result<Option<ExitStatus>, KubernetesError> {
        let size = console.terminal().map(Terminal::size).transpose()?;
        let is_terminal = size.is_some();
        let mut attached = self.exec(pod, container, command, AttachParams::default().stdin(true).tty(is_terminal).stderr(!is_terminal)).await?;
        let (input, output, mut sizes) = (attached.stdin(), frames(&mut attached), attached.terminal_size());
        let mut resize = async |width: u16, height: u16| {
            let resized = OptionFuture::from(sizes.as_mut().map(|sizes| sizes.send(TerminalSize { width, height }))).await.unwrap_or(Ok(()));
            resized.unwrap_or_else(|error| tracing::debug!(error = %Report::new(error), "could not resize the terminal of a command"));
        };
        if let Some(window) = size {
            resize(window.ws_col, window.ws_row).await;
        }
        let input = input.ok_or_else(|| KubernetesError::Disconnected { pod: pod.to_owned(), source: None })?;
        let relaying = console.interact(
            input,
            async |streams| relay(output, streams, is_terminal).await,
            async |window| {
                resize(window.ws_col, window.ws_row).await;
                Ok(())
            },
            KubernetesError::from,
        );
        match relaying.await? {
            ControlFlow::Continue(()) => exit_status(pod, attached).await.map(Some),
            ControlFlow::Break(()) => Ok(None),
        }
    }

    pub(crate) async fn stream_output(&self, pod: &str, command: &[String]) -> Result<impl Stream<Item = Result<Bytes, KubernetesError>> + Send + use<>, KubernetesError> {
        let mut attached = self.exec(pod, None, command, AttachParams::default()).await?;
        let frames = frames(&mut attached).boxed();
        Ok(stream::try_unfold((pod.to_owned(), attached, frames, Capture::default()), async |(pod, attached, mut frames, mut stderr)| {
            loop {
                match frames.try_next().await? {
                    Some(Either::Left(bytes)) => break Ok(Some((bytes, (pod, attached, frames, stderr)))),
                    Some(Either::Right(bytes)) => stderr.push(&bytes),
                    None => break completed(&pod, attached, stderr).await.map(|_| None),
                }
            }
        }))
    }

    pub(crate) async fn feed(&self, pod: &str, command: &[String], input: impl AsyncRead + Send) -> Result<String, KubernetesError> {
        let disconnected = || KubernetesError::Disconnected { pod: pod.to_owned(), source: None };
        let mut attached = self.exec(pod, None, command, AttachParams::default().stdin(true).stdout(false)).await?;
        let stdin = attached.stdin().ok_or_else(disconnected)?;
        let (mut stderr, ended) = (Capture::default(), CancellationToken::new());
        let mut delivering = pin!(deliver(input, stdin, &ended));
        let is_delivered = {
            let mut reading = pin!(frames(&mut attached).try_for_each(|frame| {
                stderr.push(&frame.into_inner());
                ready(Ok(()))
            }));
            tokio::select! {
                biased;
                read = reading.as_mut() => read.map(|()| false)?,
                sent = delivering.as_mut() => {
                    sent?;
                    reading.await.map(|()| true)?
                }
            }
        };
        let stderr = completed(pod, attached, stderr).await?;
        if !is_delivered {
            ended.cancel();
            delivering.await?;
        }
        Ok(stderr)
    }

    async fn exec(&self, pod: &str, container: Option<&str>, command: &[String], params: AttachParams) -> Result<AttachedProcess, KubernetesError> {
        let size = Some(BUFFER);
        let params = AttachParams { container: container.map(str::to_owned), max_stdin_buf_size: size, max_stdout_buf_size: size, max_stderr_buf_size: size, ..params };
        Ok(self.objects::<Pod>().exec(pod, command, &params).await?)
    }
}

async fn deliver(input: impl AsyncRead, mut stdin: WriteHalf<SimplexStream>, ended: &CancellationToken) -> Result<(), KubernetesError> {
    let (mut input, mut chunk, mut is_open) = (pin!(input), Vec::<u8>::with_capacity(BUFFER), true);
    while input.read_buf(&mut chunk).await.map_err(KubernetesError::Archive)? > 0 {
        is_open = is_open && matches!(ended.run_until_cancelled(stdin.write_all(&chunk)).await, Some(Ok(())));
        chunk.clear();
    }
    if is_open {
        drop(ended.run_until_cancelled(stdin.shutdown()).await);
    }
    Ok(())
}

async fn completed(pod: &str, attached: AttachedProcess, stderr: Capture) -> Result<String, KubernetesError> {
    let stderr = String::from_utf8_lossy_owned(stderr.finish().into()).trim_end().to_owned();
    match exit_status(pod, attached).await? {
        ExitStatus::Exited(0) => Ok(stderr),
        status => Err(KubernetesError::Failed { pod: pod.to_owned(), status, output: stderr }),
    }
}

fn frames(attached: &mut AttachedProcess) -> impl Stream<Item = Result<Either<Bytes, Bytes>, KubernetesError>> + Send + use<> {
    let output = stream::iter(attached.stdout()).flat_map(ReaderStream::new).map_ok(Either::Left);
    let errors = stream::iter(attached.stderr()).flat_map(ReaderStream::new).map_ok(Either::Right);
    stream::select(output, errors).map_err(|failure| kube::Error::ReadEvents(failure).into())
}

async fn relay(
    frames: impl Stream<Item = Result<Either<Bytes, Bytes>, KubernetesError>>,
    streams: &mut OutputStreams<impl AsyncWrite + Unpin, impl AsyncWrite + Unpin>,
    is_terminal: bool,
) -> Result<ControlFlow<()>, KubernetesError> {
    let mut frames = pin!(frames);
    while let Some(frame) = frames.try_next().await? {
        match frame {
            Either::Left(bytes) => streams.stdout.write(&bytes).await,
            Either::Right(bytes) => streams.stderr.write(&bytes).await,
        }?;
        if !is_terminal && streams.has_closed_stream() {
            return Ok(ControlFlow::Break(()));
        }
    }
    Ok(ControlFlow::Continue(()))
}

async fn exit_status(pod: &str, mut attached: AttachedProcess) -> Result<ExitStatus, KubernetesError> {
    let Some(ended) = OptionFuture::from(attached.take_status()).await.flatten() else {
        return Err(KubernetesError::Disconnected { pod: pod.to_owned(), source: attached.join().await.err().map(Into::into) });
    };
    let causes = ended.details.iter().flat_map(|details| details.causes.iter().flatten());
    let code = causes.filter(|cause| cause.reason.as_deref() == Some("ExitCode")).find_map(|cause| cause.message.as_ref()?.parse().ok());
    match (ended.status.as_deref(), code) {
        (Some("Success"), _) => Ok(ExitStatus::Exited(0)),
        (_, Some(code)) => Ok(ExitStatus::Exited(code)),
        (_, None) => Err(KubernetesError::Command { pod: pod.to_owned(), reason: ended.message.or(ended.reason).unwrap_or_default() }),
    }
}

// --- [PORTS]

impl Namespace {
    pub async fn port(&self, pod: &str, port: NonZero<u16>) -> Result<impl AsyncRead + AsyncWrite + Send + Unpin + use<>, KubernetesError> {
        let mut forwarder = self.objects::<Pod>().portforward(pod, &[port.get()]).await?;
        let taken = forwarder.take_stream(port.get()).zip(forwarder.take_error(port.get()));
        let (stream, refusal) = taken.ok_or_else(|| KubernetesError::Disconnected { pod: pod.to_owned(), source: None })?;
        let refused = stream::once(async move { refusal.now_or_never().flatten() }).filter_map(ready).map(|reason| Err::<Bytes, _>(io::Error::new(ErrorKind::ConnectionRefused, reason)));
        let (reader, writer) = split(stream);
        Ok(join(reader.chain(StreamReader::new(Box::pin(refused))), writer))
    }
}
