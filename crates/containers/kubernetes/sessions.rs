use core::future::ready;
use core::num::NonZero;
use core::ops::ControlFlow;
use core::{iter, time::Duration};
use std::collections::{BTreeMap, BTreeSet};
use std::error::Report;
use std::io::{self, ErrorKind};

use futures::future::OptionFuture;
use futures::stream::{self, BoxStream, StreamExt, TryStreamExt};
use futures::{AsyncBufRead, AsyncBufReadExt, FutureExt, SinkExt, Stream, TryFutureExt};
use jiff::Timestamp;
use k8s_openapi::api::core::v1::Pod;
use kube::ResourceExt;
use kube::api::{AttachParams, AttachedProcess, ListParams, LogParams, TerminalSize};
use kube::core::Selector;
use kube::runtime::{WatchStreamExt, watcher};
use tokio::io::{AsyncRead, AsyncReadExt, AsyncWrite, join, split};
use tokio::time::{sleep, timeout};
use tokio_util::bytes::Bytes;
use tokio_util::io::{ReaderStream, StreamReader, simplex};
use zirbana_terminal::capture::Capture;
use zirbana_terminal::console::{Console, OutputStream};
use zirbana_terminal::logs::{Log, Opening};
use zirbana_terminal::process::{CommandOutput, ExitStatus, Process, line};
use zirbana_terminal::raw_mode::Terminal;

use crate::client::Namespace;
use crate::errors::{KubernetesError, ObjectName};

// --- [VALUES] --------------------------------------------------------------------------

const BUFFER: usize = 1 << 16;

// --- [TYPES] ---------------------------------------------------------------------------

// --- [LOGS]

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct PodLine {
    pub pod: String,
    pub container: String,
    pub line: Line,
}

struct Instance {
    id: String,
    is_previous: bool,
}

struct ContainerLog {
    namespace: Namespace,
    uid: String,
    pod: String,
    container: String,
    follow: bool,
    instance: Option<String>,
}

impl ContainerLog {
    async fn next(&self, opening: Opening, unread: Selection) -> Result<Option<Instance>, KubernetesError> {
        let next = |pod: Option<Pod>| self.instance(pod.filter(|pod| pod.metadata.uid.as_ref() == Some(&self.uid)).as_ref(), opening, unread);
        if unread.follow {
            self.namespace.settle(&self.pod, None, |pod| next(pod).map_break(Ok).map_continue(|()| "its container has not started".to_owned())).await
        } else {
            Ok(next(self.namespace.objects().get_opt(&self.pod).await?).break_value().flatten())
        }
    }

    fn instance(&self, pod: Option<&Pod>, opening: Opening, unread: Selection) -> ControlFlow<Option<Instance>> {
        let Some(status) = pod.and_then(|pod| pod.status.as_ref()) else { return ControlFlow::Break(None) };
        let mut containers = iter::chain(&status.init_container_statuses, &status.container_statuses).flatten();
        let observed = containers.find(|observed| observed.name == self.container);
        let state = observed.and_then(|observed| observed.state.as_ref());
        let goes_on = unread.follow && state.is_some_and(|state| state.running.is_some());
        let previous = observed.and_then(|observed| observed.last_state.as_ref()?.terminated.as_ref()?.container_id.clone());
        let current = observed.filter(|_| state.is_some_and(|state| state.waiting.is_none())).and_then(|observed| observed.container_id.clone());
        let instances = iter::chain(previous.map(|id| Instance { id, is_previous: true }), current.map(|id| Instance { id, is_previous: false })).collect::<Vec<_>>();
        let first = unread.tail.map_or(0, |_| instances.len().saturating_sub(1));
        let opened = self.instance.as_ref().map(|opened| instances.iter().position(|instance| instance.id == *opened).map_or(0, |index| index + usize::from(opening == Opening::Ended)));
        let next = opened.unwrap_or(first).min(instances.len().saturating_sub(usize::from(goes_on)));
        match (instances.into_iter().nth(next), status.phase.as_deref()) {
            (Some(instance), _) => ControlFlow::Break(Some(instance)),
            (None, Some("Succeeded" | "Failed")) => ControlFlow::Break(None),
            (None, _) => ControlFlow::Continue(()),
        }
    }

    fn failed(&self) -> impl Fn(kube::Error) -> KubernetesError + Send + use<> {
        let (pod, container) = (self.pod.clone(), self.container.clone());
        move |failure| KubernetesError::Log { pod: pod.clone(), container: container.clone(), source: Box::new(failure.into()) }
    }
}

impl Log for ContainerLog {
    type Error = KubernetesError;

    async fn open(&mut self, opening: Opening, unread: Selection) -> Result<Option<BoxStream<'static, Result<Line, KubernetesError>>>, KubernetesError> {
        self.follow = unread.follow;
        let Some(Instance { id, is_previous }) = self.next(opening, unread).await? else { return Ok(None) };
        self.instance = Some(id);
        let Selection { since, tail, follow, .. } = unread;
        let params = LogParams {
            container: Some(self.container.clone()),
            follow: follow && !is_previous,
            previous: is_previous,
            since_time: since.and_then(|since| k8s_openapi::jiff::Timestamp::new(since.as_second(), since.subsec_nanosecond()).ok()),
            tail_lines: tail.map(|lines| i64::try_from(lines).unwrap_or(i64::MAX)),
            timestamps: true,
            ..LogParams::default()
        };
        match self.namespace.objects::<Pod>().log_stream(&self.pod, &params).await.map_err(self.failed()) {
            Err(absent) if matches!(absent.kind(), ErrorKind::NotFound | ErrorKind::InvalidInput) => Ok(Some(stream::empty().boxed())),
            output => Ok(Some(lines(output?, since).map_err(self.failed()).boxed())),
        }
    }

    fn is_lost(&self, failure: &KubernetesError) -> bool { self.follow && matches!(failure, KubernetesError::Log { .. }) && failure.is_transient() }
}

// --- [COMMANDS]

#[derive(Debug, Clone, Copy)]
pub struct Commands<'client> {
    namespace: &'client Namespace,
    pod: &'client str,
    container: Option<&'client str>,
    input: &'client [u8],
    limit: Duration,
}

impl<'client> Commands<'client> {
    // --- [SETTINGS]

    pub const fn container(self, name: &'client str) -> Self { Self { container: Some(name), ..self } }

    pub const fn with_input(self, input: &'client [u8]) -> Self { Self { input, ..self } }

    pub const fn within(self, limit: Duration) -> Self { Self { limit, ..self } }

    // --- [EXECUTION]

    pub async fn open(self, words: impl IntoIterator<Item: AsRef<str>>) -> Result<Process<KubernetesError>, KubernetesError> { self.start(words, Capture::default()).await }

    pub async fn run(self, words: impl IntoIterator<Item: AsRef<str>>) -> Result<CommandOutput, KubernetesError> {
        self.bounded(async { self.start(words, Capture::new(NonZero::<usize>::MAX)).await?.output(self.input).await }).await
    }

    pub async fn exec(self, words: impl IntoIterator<Item: AsRef<str>>) -> Result<Vec<u8>, KubernetesError> { self.bounded(async { self.open(words).await?.success(self.input).await }).await }

    async fn bounded<T>(self, work: impl Future<Output = Result<T, KubernetesError>>) -> Result<T, KubernetesError> {
        timeout(self.limit, work).await.map_err(|source| KubernetesError::TimedOut { subject: format!("a command in pod `{}`", self.pod), source })?
    }

    async fn start(self, words: impl IntoIterator<Item: AsRef<str>>, mut diagnostics: Capture) -> Result<Process<KubernetesError>, KubernetesError> {
        let (words, [pod, subject]) = (owned(words), [self.pod; 2].map(str::to_owned));
        let mut attached = self.attach(&words, AttachParams::default().stdin(true)).await?;
        let (input, output, (sink, stdout)) = (self.input_of(&mut attached)?, frames(&mut attached), simplex::new(BUFFER));
        let ended = async move {
            _ = Console::new(sink, &mut diagnostics).relay(output).await?;
            Ok((exit_status(&pod, attached).await?, diagnostics))
        };
        Ok(Process::new(line(&words), input, stdout, ended, move |source| KubernetesError::Failed { pod: subject.clone(), source }))
    }

    async fn attach(self, words: &[String], params: AttachParams) -> Result<AttachedProcess, KubernetesError> {
        let size = Some(BUFFER);
        let params = AttachParams { container: self.container.map(str::to_owned), max_stdin_buf_size: size, max_stdout_buf_size: size, max_stderr_buf_size: size, ..params };
        Ok(self.namespace.objects::<Pod>().exec(self.pod, words, &params).await?)
    }

    fn input_of(self, attached: &mut AttachedProcess) -> Result<impl AsyncWrite + Send + use<>, KubernetesError> {
        attached.stdin().ok_or_else(|| KubernetesError::Disconnected { pod: self.pod.to_owned(), source: None })
    }

    // --- [INTERACTION]

    pub async fn interact(self, words: impl IntoIterator<Item: AsRef<str>>, console: Console<'_>) -> Result<Option<ExitStatus>, KubernetesError> {
        let size = console.terminal.as_ref().map(Terminal::size).transpose()?;
        let is_terminal = size.is_some();
        let mut attached = self.attach(&owned(words), AttachParams::default().stdin(true).tty(is_terminal).stderr(!is_terminal)).await?;
        let (input, output, mut sizes) = (self.input_of(&mut attached)?, frames(&mut attached), attached.terminal_size());
        let mut resize = async |width: u16, height: u16| {
            let resized = OptionFuture::from(sizes.as_mut().map(|sizes| sizes.send(TerminalSize { width, height }))).await.unwrap_or(Ok(()));
            resized.unwrap_or_else(|error| tracing::debug!(error = %Report::new(error), "could not resize the terminal of a command"));
        };
        if let Some(window) = size {
            resize(window.ws_col, window.ws_row).await;
        }
        match console.interact(input, async |console| console.relay(output).await, async |window| resize(window.ws_col, window.ws_row).await).await? {
            ControlFlow::Continue(()) => exit_status(self.pod, attached).await.map(Some),
            ControlFlow::Break(()) => Ok(None),
        }
    }
}

// --- [OPERATIONS] ----------------------------------------------------------------------

// --- [LOGS]

impl Namespace {
    pub fn logs(&self, labels: &BTreeMap<String, String>, selection: Selection) -> impl Stream<Item = Result<PodLine, KubernetesError>> + Send + use<> {
        let left = selection.left();
        let selection = Selection { follow: selection.follow && !left.is_zero(), ..selection };
        let selector = self.owner.labels().into_iter().chain(labels.clone()).collect::<Selector>();
        let pods = if selection.follow { self.changes(&selector).take_until(async move { sleep(left).await }).boxed() } else { self.listed(&selector).boxed() };
        self.lines(pods, selection)
    }

    pub fn pod_logs(&self, pod: &str, selection: Selection) -> impl Stream<Item = Result<PodLine, KubernetesError>> + Send + use<> {
        let (api, name) = (self.objects::<Pod>(), pod.to_owned());
        let reading = async move { Ok::<_, KubernetesError>(stream::iter(api.get_opt(&name).await?).map(Ok::<_, KubernetesError>)) };
        self.lines(reading.try_flatten_stream().boxed(), selection)
    }

    fn lines(&self, pods: BoxStream<'static, Result<Pod, KubernetesError>>, selection: Selection) -> impl Stream<Item = Result<PodLine, KubernetesError>> + Send + use<> {
        let (namespace, mut known) = (self.clone(), BTreeSet::new());
        let logs = pods.map_ok(move |pod| {
            let (uid, name) = (pod.uid().unwrap_or_default(), pod.name_any());
            let containers = pod.spec.iter().flat_map(|spec| iter::chain(spec.init_containers.iter().flatten(), &spec.containers)).filter(|_| !known.contains(&uid));
            let logs = containers.map(|container| {
                let (pod, container) = (name.clone(), container.name.clone());
                let log = ContainerLog { namespace: namespace.clone(), uid: uid.clone(), pod: pod.clone(), container: container.clone(), follow: false, instance: None };
                Ok::<_, KubernetesError>(selection.read(log).map_ok(move |line| PodLine { pod: pod.clone(), container: container.clone(), line }).boxed())
            });
            let logs = stream::iter(logs.collect::<Vec<_>>());
            known.insert(uid);
            logs
        });
        logs.try_flatten().try_flatten_unordered(None)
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

fn lines(output: impl AsyncBufRead + Send + 'static, since: Option<Timestamp>) -> impl Stream<Item = Result<Line, kube::Error>> + Send {
    stream::try_unfold((Box::pin(output), since), async |(mut output, since)| {
        let mut record = Vec::new();
        let read = output.read_until(b'\n', &mut record).await.map_err(kube::Error::ReadEvents)?;
        let (stamp, bytes) = record.split_at(record.iter().position(|&byte| byte == b' ').map_or(0, |space| space + 1));
        let at = str::from_utf8(stamp).ok().and_then(|stamp| stamp.trim_end().parse().ok());
        let (at, bytes) = at.map_or_else(|| (since.unwrap_or(Timestamp::UNIX_EPOCH), record.as_slice()), |at| (at, bytes));
        Ok::<_, kube::Error>((read > 0).then(|| (Line { at, stream: OutputStream::Stdout, bytes: bytes.to_vec() }, (output, since))))
    })
}

// --- [COMMANDS]

impl Namespace {
    pub const fn commands<'client>(&'client self, pod: &'client str) -> Commands<'client> { Commands { namespace: self, pod, container: None, input: &[], limit: Duration::from_mins(2) } }
}

fn owned(words: impl IntoIterator<Item: AsRef<str>>) -> Vec<String> { words.into_iter().map(|word| word.as_ref().to_owned()).collect() }

fn frames(attached: &mut AttachedProcess) -> impl Stream<Item = Result<(OutputStream, Bytes), KubernetesError>> + Send + use<> {
    let output = stream::iter(attached.stdout()).flat_map(ReaderStream::new).map_ok(|bytes| (OutputStream::Stdout, bytes));
    let errors = stream::iter(attached.stderr()).flat_map(ReaderStream::new).map_ok(|bytes| (OutputStream::Stderr, bytes));
    stream::select(output, errors).map_err(|failure| kube::Error::ReadEvents(failure).into())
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
        (_, None) => Err(KubernetesError::Refused { object: ObjectName::of::<Pod>(pod), reason: ended.message.or(ended.reason).unwrap_or_default() }),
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

// --- [EXPORTS] -------------------------------------------------------------------------

pub use zirbana_terminal::logs::{Line, Selection};
