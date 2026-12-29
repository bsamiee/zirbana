use std::collections::{BTreeMap, VecDeque};

use bollard_buildkit_proto::google::protobuf::Timestamp;
use bollard_buildkit_proto::moby::buildkit::v1::{SolveResponse, StatusResponse, Vertex, VertexLog, VertexStatus, VertexWarning};
use itertools::Itertools;
use secrecy::{ExposeSecret, SecretString};
use tonic::{Response, Status};
use zirbana_docker::containers::output::Stream;
use zirbana_docker::progress::{Event, Observer, Reporter, Step};

use crate::errors::BuildError;
use crate::secrets::Redaction;

// --- [TYPES] ---------------------------------------------------------------------------

struct Operation {
    step: Step,
    unmasked: BTreeMap<Stream, Vec<u8>>,
    printed: VecDeque<u8>,
    ending: Option<Event>,
    error: Option<SecretString>,
}

impl Operation {
    const fn new(step: Step) -> Self { Self { step, unmasked: BTreeMap::new(), printed: VecDeque::new(), ending: None, error: None } }

    fn print(&mut self, reporter: &Reporter, stream: Stream, shown: &[u8]) {
        const KEPT: usize = 64 * 1024;
        let (_, end) = shown.split_at(shown.len().saturating_sub(KEPT));
        self.printed.retain_back(KEPT - end.len());
        self.printed.extend(end);
        reporter.print(&self.step, stream, shown);
    }

    fn flush(&mut self, reporter: &Reporter, redaction: &Redaction<'_>) {
        for (stream, mut unmasked) in core::mem::take(&mut self.unmasked) {
            redaction.bytes(&mut unmasked);
            self.print(reporter, stream, &unmasked);
        }
    }
}

pub(super) struct Progress<'build> {
    build: Step,
    reporter: Reporter,
    redaction: &'build Redaction<'build>,
    operations: BTreeMap<String, Operation>,
}

impl<'build> Progress<'build> {
    pub(super) fn new(name: &str, observer: Option<Observer>, redaction: &'build Redaction<'build>) -> Self {
        let (build, reporter) = (Step::new(name), Reporter::new(observer));
        reporter.report(&build, Event::Started);
        Self { build, reporter, redaction, operations: BTreeMap::new() }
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
                operation.flush(&self.reporter, self.redaction);
                self.reporter.report(&operation.step, ending);
            }
        }
    }

    fn operation(&mut self, digest: &str) -> (&mut Operation, &Reporter) {
        (self.operations.entry(digest.to_owned()).or_insert_with(|| Operation::new(self.build.part(digest, digest))), &self.reporter)
    }

    fn observe(&mut self, Vertex { digest, name, started, completed, cached, error, .. }: Vertex) {
        let (step, reason) = (self.build.part(&digest, &self.redaction.text(name.into())), self.redaction.text(error.as_str().into()).into_owned());
        let (operation, reporter) = self.operation(&digest);
        operation.step = step;
        started.into_iter().for_each(|_| reporter.report(&operation.step, Event::Started));
        operation.ending = completed.map(|_| Some(reason).filter(|reason| !reason.is_empty()).map_or(Event::Completed { cached }, |reason| Event::Failed { reason }));
        operation.error = Some(error).filter(|error| !error.is_empty()).map(SecretString::from);
    }

    fn transfer(&mut self, VertexStatus { id, vertex, current, total, completed, .. }: VertexStatus) {
        let id = self.redaction.text(id.into()).into_owned();
        let (operation, reporter) = self.operation(&vertex);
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
        let redaction = self.redaction;
        let (operation, reporter) = self.operation(&vertex);
        let held = operation.unmasked.entry(stream).or_default();
        held.append(&mut msg);
        let unmasked = redaction.chunk(held);
        let shown = core::mem::replace(held, unmasked);
        operation.print(reporter, stream, &shown);
    }

    fn warn(&mut self, VertexWarning { vertex, short, detail, url, .. }: VertexWarning) {
        let text = core::iter::once(short).chain(detail).map(|line| self.redaction.text(String::from_utf8_lossy(&line)).into_owned()).join("\n");
        let url = Some(self.redaction.text(url.into()).into_owned()).filter(|url| !url.is_empty());
        let (operation, reporter) = self.operation(&vertex);
        reporter.report(&operation.step, Event::Warning { text, url });
    }

    // --- [COMPLETION]

    pub(super) fn finish(mut self, answer: Result<Result<Response<SolveResponse>, Status>, BuildError>) -> Result<SolveResponse, BuildError> {
        self.operations.values_mut().for_each(|operation| operation.flush(&self.reporter, self.redaction));
        let outcome = answer.and_then(|answer| match answer {
            Ok(answer) => {
                for Operation { step, error, .. } in self.operations.values() {
                    if let Some(error) = error {
                        let error = self.redaction.text(error.expose_secret().into());
                        tracing::warn!(build = self.build.name.as_str(), step = step.name.as_str(), %error, "BuildKit finished the build without this step");
                    }
                }
                Ok(answer.into_inner())
            }
            Err(status) => Err(self.failure(status)),
        });
        self.reporter.report(&self.build, Event::from(&outcome));
        outcome
    }

    fn failure(&mut self, status: Status) -> BuildError {
        let errors = self.operations.iter().filter_map(|(digest, operation)| Some((digest, operation.error.as_ref()?.expose_secret())));
        let failed = errors.filter(|(_, error)| status.message().contains(*error)).max_by_key(|(_, error)| (status.message().ends_with(*error), error.len()));
        let failed = failed.map(|(digest, error)| (digest.clone(), error.rsplit_once("exit code: ").and_then(|(_, code)| code.trim().parse().ok())));
        let (name, (operation, code)) = (self.build.name.clone(), failed.and_then(|(digest, code)| Some((self.operations.remove(&digest)?, code))).unzip());
        let (step, output) = operation.map(|Operation { step, mut printed, .. }| (step.name, String::from_utf8_lossy(printed.make_contiguous()).trim().into())).unzip();
        match (step, code.flatten()) {
            (Some(step), Some(code)) => BuildError::Command { name, step, code, output: output.unwrap_or_default() },
            (step, _) => BuildError::Solve { name, step, output: output.unwrap_or_default(), status: Box::new(self.redaction.status(status)) },
        }
    }
}
