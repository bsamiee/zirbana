use core::num::NonZero;

use nonempty_collections::NEVec;

use crate::app::App;
use crate::app::process::{Grpc, Lifecycle, Probe, Process, Ready};
use crate::app::source::Source;
use crate::errors::{Refusal, Site};
use crate::names::Folder;
use crate::reference::ProcessReference;
use crate::schema::{builder, record};

// --- [TYPES] ---------------------------------------------------------------------------

#[record]
#[schemars(description = "Description of what a process answers.")]
pub enum Api {
    #[schemars(description = "HTTP operations of an OpenAPI document, version 3.0 to 3.2.", transform = builder(&["document"]))]
    Openapi {
        #[schemars(description = "Document as JSON or YAML, relative to the app's folder. Files it refers to stand in that folder too.")]
        document: Folder,
        #[schemars(
            description = "Command that prints the document as JSON. It runs on your computer in the app's folder with the settings of the process, and `generate` writes what it prints into \
                `document`. \
            By default the file stays as you wrote it."
        )]
        #[schemars(with = "Option<Vec<String>>", length(min = 1))]
        print: Option<NEVec<String>>,
    },
    #[schemars(description = "gRPC services of `.proto` files. The proxy and the readiness probe speak HTTP/2 without TLS to the process then.", transform = builder(&["protos"]))]
    Grpc {
        #[schemars(description = "Folder of the `.proto` files, relative to the app's folder. Their imports start there.")]
        protos: Folder,
    },
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Protocol {
    Http1,
    Http2,
}

impl Process {
    #[must_use]
    pub const fn protocol(&self) -> Protocol {
        match self.api {
            Some(Api::Grpc { .. }) => Protocol::Http2,
            Some(Api::Openapi { .. }) | None => Protocol::Http1,
        }
    }

    #[must_use]
    pub fn lifecycle(&self, port: Option<NonZero<u16>>) -> Lifecycle<NonZero<u16>> {
        let implied = match self.protocol() {
            Protocol::Http1 => None,
            Protocol::Http2 => Some(Ready { probe: Probe::Grpc(Grpc { port: None, service: None }), .. }),
        };
        let keep = self.keep.clone();
        Lifecycle { ready: keep.ready.or(implied), ..keep }.at(port)
    }
}

impl App {
    #[must_use]
    pub fn api(&self, process: &Process) -> Option<Api> {
        process.api.clone().map(|api| match api {
            Api::Openapi { document, print } => Api::Openapi { document: self.folder(&document), print },
            Api::Grpc { protos } => Api::Grpc { protos: self.folder(&protos) },
        })
    }

    #[must_use]
    pub fn calls(&self, process: &ProcessReference) -> bool { self.resources.values().any(|request| request.try_as_process_ref() == Some(process)) }

    #[must_use]
    pub fn without_documents(&self) -> Self {
        let app = self.clone();
        let processes = app.processes.into_iter().map(|(name, process)| {
            let api = process.api.filter(|api| matches!(api, Api::Grpc { .. }));
            (name, Process { api, ..process })
        });
        Self { processes: processes.collect(), ..app }
    }
}

// --- [OPERATIONS] ----------------------------------------------------------------------

pub(super) fn check(app: &App, process: &Process, at: &Site) -> impl Iterator<Item = Refusal> + use<> {
    let unanswered = match (&process.api, &app.source) {
        (None, _) => None,
        (Some(_), _) if process.run.is_task() => Some("a task answers nobody. Describe the process that listens"),
        (Some(_), Source::Files(_)) => Some("a file server answers with files alone"),
        (Some(_), Source::Base(_) | Source::Dockerfile(_) | Source::Image(_)) => process.port.is_none().then_some("needs the `port` that answers what this describes"),
    };
    let unprintable = match (&process.api, &app.source) {
        (Some(Api::Openapi { print: Some(_), .. }), Source::Image(_)) => Some("an existing image has no program on this computer that could print it"),
        (Some(Api::Openapi { document, print: Some(_) }), _) =>
            document.extension().is_none_or(|extension| extension != "json").then_some("prints JSON, so `document` needs a name that ends in `.json`"),
        (Some(Api::Openapi { print: None, .. } | Api::Grpc { .. }) | None, _) => None,
    };
    at.faults([(&["api"], unanswered.map(str::to_owned)), (&["api", "openapi", "print"], unprintable.map(str::to_owned))])
}
