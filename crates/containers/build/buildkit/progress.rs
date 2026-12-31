use core::error::Error;
use core::iter;
use core::mem::take;
use std::collections::{BTreeMap, VecDeque};
use std::error::Report;

use bollard_buildkit_proto::google::{protobuf::Timestamp, rpc};
use bollard_buildkit_proto::moby::buildkit::v1::{SolveResponse, StatusResponse, Vertex, VertexLog, VertexStatus, VertexWarning};
use itertools::Itertools;
use prost::Message;
use serde::{Deserialize, de::DeserializeOwned};
use serde_json::Deserializer;
use tonic::{Code, Status};
use zirbana_docker::output::Stream;
use zirbana_docker::progress::{Event, Observer, Reporter, Step};

use crate::errors::BuildError;
use crate::secrets::Mask;

// --- [TYPES] ---------------------------------------------------------------------------

struct Operation {
    step: Step,
    unprinted: BTreeMap<Stream, Vec<u8>>,
    printed: VecDeque<u8>,
    ending: Option<Event>,
    error: Option<String>,
    has_inputs: bool,
}

impl Operation {
    const fn new(step: Step) -> Self { Self { step, unprinted: BTreeMap::new(), printed: VecDeque::new(), ending: None, error: None, has_inputs: false } }

    fn print(&mut self, reporter: &Reporter, stream: Stream, shown: &[u8]) {
        const LIMIT: usize = 64 * 1024;
        let (_, end) = shown.split_at(shown.len().saturating_sub(LIMIT));
        self.printed.retain_back(LIMIT - end.len());
        self.printed.extend(end);
        reporter.print(&self.step, stream, shown);
    }

    fn flush(&mut self, reporter: &Reporter, mask: &Mask) { take(&mut self.unprinted).into_iter().for_each(|(stream, unprinted)| self.print(reporter, stream, &mask.bytes(&unprinted))) }
}

pub(super) struct Progress {
    build: Step,
    reporter: Reporter,
    mask: Mask,
    operations: BTreeMap<String, Operation>,
}

impl Progress {
    pub(super) fn new(name: &str, observer: Option<Observer>, mask: Mask) -> Self {
        let (build, reporter) = (Step::new(name), Reporter::new(observer));
        reporter.report(&build, Event::Started);
        Self { build, reporter, mask, operations: BTreeMap::new() }
    }

    // --- [REPORTS]

    pub(super) fn record(&mut self, StatusResponse { vertexes, statuses, logs, warnings }: StatusResponse) {
        let moment = |time: &Option<Timestamp>| time.as_ref().map(|time| (time.seconds, time.nanos));
        vertexes.into_iter().sorted_by_key(|vertex| (moment(&vertex.started), moment(&vertex.completed))).for_each(|vertex| self.observe(vertex));
        statuses.into_iter().for_each(|status| self.transfer(status));
        logs.into_iter().for_each(|log| self.print(log));
        warnings.into_iter().for_each(|warning| self.warn(warning));
        for operation in self.operations.values_mut() {
            if let Some(ending) = operation.ending.take() {
                operation.flush(&self.reporter, &self.mask);
                self.reporter.report(&operation.step, ending);
            }
        }
    }

    fn operation(&mut self, digest: &str) -> (&mut Operation, &Reporter, &Mask) {
        (self.operations.entry(digest.to_owned()).or_insert_with(|| Operation::new(self.build.part(digest, digest))), &self.reporter, &self.mask)
    }

    fn observe(&mut self, Vertex { digest, inputs, name, started, completed, cached, error, .. }: Vertex) {
        let step = self.build.part(&digest, &self.mask.text(&name));
        let (operation, reporter, mask) = self.operation(&digest);
        (operation.step, operation.has_inputs) = (step, !inputs.is_empty());
        started.into_iter().for_each(|_| reporter.report(&operation.step, Event::Started));
        operation.error = Some(mask.text(&error)).filter(|error| !error.is_empty());
        operation.ending = completed.map(|_| operation.error.clone().map_or(Event::Completed { cached }, |reason| Event::Failed { reason }));
    }

    fn transfer(&mut self, VertexStatus { id, vertex, current, total, completed, .. }: VertexStatus) {
        let (operation, reporter, mask) = self.operation(&vertex);
        let id = mask.text(&id);
        let step = operation.step.part(&id, &id);
        let advanced = (current > 0).then(|| Event::advanced(current, total));
        let events = [Some(Event::Started), advanced, completed.map(|_| Event::Completed { cached: false })];
        events.into_iter().flatten().for_each(|event| reporter.report(&step, event));
    }

    fn print(&mut self, VertexLog { vertex, stream, mut msg, .. }: VertexLog) {
        const STDOUT: i64 = 1;
        let stream = match stream {
            STDOUT => Stream::Stdout,
            _ => Stream::Stderr,
        };
        let (operation, reporter, mask) = self.operation(&vertex);
        let unprinted = operation.unprinted.entry(stream).or_default();
        unprinted.append(&mut msg);
        let shown = mask.chunk(unprinted);
        operation.print(reporter, stream, &shown);
    }

    fn warn(&mut self, VertexWarning { vertex, short, detail, url, .. }: VertexWarning) {
        let (operation, reporter, mask) = self.operation(&vertex);
        let text = iter::once(short).chain(detail).map(|line| String::from_utf8_lossy_owned(mask.bytes(&line))).join("\n");
        let url = Some(mask.text(&url)).filter(|url| !url.is_empty());
        reporter.report(&operation.step, Event::Warning { text, url });
    }

    // --- [COMPLETION]

    pub(super) fn finish(mut self, answer: Result<SolveResponse, Status>) -> Result<SolveResponse, BuildError> {
        self.operations.values_mut().for_each(|operation| operation.flush(&self.reporter, &self.mask));
        let outcome = answer.map_err(|status| self.failure(&status)).inspect(|_| {
            let omitted = self.operations.values().filter_map(|operation| Some((&operation.step.name, operation.error.as_ref()?)));
            omitted.for_each(|(step, error)| tracing::warn!(build = self.build.name.as_str(), step = step.as_str(), %error, "BuildKit finished the build without this step"));
        });
        self.reporter.report(&self.build, Event::from(&outcome));
        outcome
    }

    fn failure(&mut self, status: &Status) -> BuildError {
        const UNKNOWN_EXIT: u32 = 255;
        let (name, reason) = (self.build.name.clone(), Box::<str>::from(self.mask.text(&reason(status))));
        let details = rpc::Status::decode(status.details()).unwrap_or_default().details;
        let detail = |kind: &str| details.iter().rfind(|detail| detail.type_url.rsplit('/').next() == Some(kind)).map(|detail| detail.value.as_slice());
        let exit = detail("gatewayapi.ExitMessage+json").and_then(read::<Exit>).map(|exit| exit.code);
        let is_cause = |operation: &&Operation| operation.error.as_ref().is_some_and(|error| reason.contains(error.as_str()));
        let unread = self.operations.values().filter(is_cause).find_map(|operation| operation.step.name.split_once(" load metadata for ")?.1.parse().ok());
        let image = unread.map(Box::new);
        let failed = detail("errdefs.Vertex+json").and_then(read::<Failed>).and_then(|vertex| self.operations.remove(&vertex.digest));
        let located = detail("errdefs.Source+json").and_then(read::<Located>);
        let failed = failed.map(|Operation { step, mut printed, has_inputs, .. }| (step.name, String::from_utf8_lossy(printed.make_contiguous()).trim().into(), has_inputs));
        let line = located.as_ref().and_then(|located| Some(located.ranges.first()?.start.line));
        match (status.code(), failed, exit, located) {
            (code, ..) if status.source().is_some() || matches!(code, Code::Unavailable | Code::Cancelled) => BuildError::Connection { reason },
            (Code::ResourceExhausted, ..) => BuildError::Exhausted { name, reason },
            (_, Some((step, output, _)), Some(code), _) if code != UNKNOWN_EXIT => BuildError::Command { name, step, code, output },
            (_, Some((step, _, true)), None, _) => BuildError::Dockerfile { name, step: Some(step), line, image, reason },
            (_, None, _, Some(_)) => BuildError::Dockerfile { name, step: None, line, image, reason },
            (_, Some((step, output, _)), ..) => BuildError::Solve { name, step: Some(step), reason, output },
            (_, None, ..) => BuildError::Solve { name, step: None, reason, output: "".into() },
        }
    }
}

// --- [FAILURES]

#[derive(Default, Deserialize)]
#[serde(rename_all = "PascalCase", default)]
struct Exit {
    code: u32,
}

#[derive(Deserialize)]
struct Failed {
    digest: String,
}

#[derive(Deserialize)]
struct Located {
    #[serde(default)]
    ranges: Vec<Range>,
}

#[derive(Deserialize)]
struct Range {
    start: Position,
}

#[derive(Deserialize)]
struct Position {
    #[serde(default)]
    line: usize,
}

// --- [OPERATIONS] ----------------------------------------------------------------------

fn read<T: DeserializeOwned>(detail: &[u8]) -> Option<T> { serde_path_to_error::deserialize(&mut Deserializer::from_slice(detail)).ok() }

pub(super) fn reason(status: &Status) -> String {
    match (status.source(), status.message()) {
        (Some(cause), _) => Report::new(cause).to_string(),
        (None, "") => status.code().to_string(),
        (None, message) => message.to_owned(),
    }
}
