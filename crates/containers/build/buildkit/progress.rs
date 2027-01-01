use core::error::Error;
use core::iter;
use core::mem::take;
use core::num::NonZero;
use std::collections::BTreeMap;
use std::error::Report;
use std::io::ErrorKind;

use bollard_buildkit_proto::google::{protobuf::Timestamp, rpc};
use bollard_buildkit_proto::moby::buildkit::v1::{SolveResponse, StatusResponse, Vertex, VertexLog, VertexStatus, VertexWarning};
use itertools::Itertools;
use prost::Message;
use serde_json::{Deserializer, Value};
use tonic::{Code, Status};
use zirbana_docker::progress::{Event, Observer, Reporter, Step};
use zirbana_terminal::{capture::Capture, console::OutputStream};

use crate::errors::BuildError;
use crate::secrets::Mask;

// --- [TYPES] ---------------------------------------------------------------------------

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
        let vertexes = vertexes.into_iter().sorted_by_key(|vertex| (moment(&vertex.started), moment(&vertex.completed))).collect::<Vec<_>>();
        vertexes.iter().for_each(|vertex| self.observe(vertex));
        statuses.into_iter().for_each(|status| self.transfer(status));
        logs.into_iter().for_each(|log| self.print(log));
        warnings.into_iter().for_each(|warning| self.warn(warning));
        for Vertex { digest, cached, .. } in vertexes.into_iter().filter(|vertex| vertex.completed.is_some()) {
            let (operation, reporter, mask) = self.operation(&digest);
            operation.flush(reporter, mask);
            reporter.report(&operation.step, operation.error.clone().map_or(Event::Completed { cached }, |reason| Event::Failed { reason }));
        }
    }

    fn operation(&mut self, digest: &str) -> (&mut Operation, &Reporter, &Mask) {
        (self.operations.entry(digest.to_owned()).or_insert_with(|| Operation { step: self.build.part(digest, digest), .. }), &self.reporter, &self.mask)
    }

    fn observe(&mut self, Vertex { digest, inputs, name, started, error, .. }: &Vertex) {
        let step = self.build.part(digest, &self.mask.text(name));
        let (operation, reporter, mask) = self.operation(digest);
        (operation.step, operation.has_inputs) = (step, !inputs.is_empty());
        started.iter().for_each(|_| reporter.report(&operation.step, Event::Started));
        operation.error = Some(mask.text(error)).filter(|error| !error.is_empty());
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
            STDOUT => OutputStream::Stdout,
            _ => OutputStream::Stderr,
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
        const UNKNOWN_EXIT: u64 = 255;
        let (name, reason) = (self.build.name.as_str().into(), Box::<str>::from(self.mask.text(&reason(status))));
        if status.source().is_some() || matches!(status.code(), Code::Unavailable | Code::Cancelled) {
            return BuildError::Connection { reason };
        }
        let details = rpc::Status::decode(status.details()).unwrap_or_default().details;
        let detail = |kind: &str| {
            let stated = details.iter().rfind(|detail| detail.type_url.rsplit('/').next() == Some(kind))?;
            serde_path_to_error::deserialize::<_, Value>(&mut Deserializer::from_slice(&stated.value)).ok()
        };
        let (exit, located) = (detail("gatewayapi.ExitMessage+json"), detail("errdefs.Source+json"));
        let code = exit.as_ref().and_then(|exit| u32::try_from(exit.pointer("/Code")?.as_u64().filter(|code| *code != UNKNOWN_EXIT)?).ok());
        let line = located.as_ref().and_then(|located| usize::try_from(located.pointer("/ranges/0/start/line")?.as_u64()?).ok());
        let is_cause = |operation: &&Operation| operation.error.as_ref().is_some_and(|error| reason.contains(error.as_str()));
        let image = self.operations.values().filter(is_cause).find_map(|operation| operation.step.name.split_once(" load metadata for ")?.1.parse().ok().map(Box::new));
        let failed = detail("errdefs.Vertex+json").and_then(|vertex| self.operations.remove(vertex.pointer("/digest")?.as_str()?));
        let kind = match (status.code(), &failed, &exit, &located) {
            (Code::ResourceExhausted, ..) => ErrorKind::StorageFull,
            (_, Some(Operation { has_inputs: true, .. }), None, _) | (_, None, _, Some(_)) => ErrorKind::InvalidInput,
            (_, Some(_), Some(_), _) if code.is_some() => ErrorKind::InvalidInput,
            _ => ErrorKind::Other,
        };
        let (step, output) = failed.map(|Operation { step, printed, .. }| (step.name.into(), String::from_utf8_lossy_owned(printed.finish().into()).trim().into())).unzip();
        BuildError::Solve { name, step, line, code, image, kind, reason, output: output.unwrap_or_default() }
    }
}

struct Operation {
    step: Step,
    unprinted: BTreeMap<OutputStream, Vec<u8>> = BTreeMap::new(),
    printed: Capture = Capture::new(const { NonZero::new(64 * 1024).unwrap() }),
    error: Option<String> = None,
    has_inputs: bool = false,
}

impl Operation {
    fn print(&mut self, reporter: &Reporter, stream: OutputStream, shown: &[u8]) {
        self.printed.push(shown);
        reporter.print(&self.step, stream, shown);
    }

    fn flush(&mut self, reporter: &Reporter, mask: &Mask) { take(&mut self.unprinted).into_iter().for_each(|(stream, unprinted)| self.print(reporter, stream, &mask.bytes(&unprinted))) }
}

// --- [OPERATIONS] ----------------------------------------------------------------------

pub(super) fn reason(status: &Status) -> String {
    match (status.source(), status.message()) {
        (Some(cause), _) => Report::new(cause).to_string(),
        (None, "") => status.code().to_string(),
        (None, message) => message.to_owned(),
    }
}
