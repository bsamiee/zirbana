use nonempty_collections::NEVec;

use crate::app::App;
use crate::app::process::{AppProcess, Grpc, Lifecycle, Probe, Process};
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

// --- [OPERATIONS] ----------------------------------------------------------------------

impl Process {
    pub const fn protocol(&self) -> Protocol {
        match self.api {
            Some(Api::Grpc { .. }) => Protocol::Http2,
            Some(Api::Openapi { .. }) | None => Protocol::Http1,
        }
    }

    pub fn lifecycle(&self) -> Lifecycle {
        let keep = self.keep.clone();
        let implied = || match self.protocol() {
            Protocol::Http1 => None,
            Protocol::Http2 => Some(Probe::Grpc(Grpc::default())),
        };
        Lifecycle { ready: keep.ready.or_else(implied), ..keep }
    }
}

impl AppProcess<'_> {
    pub fn api(self) -> Option<Api> {
        self.process.api.clone().map(|api| match api {
            Api::Openapi { document, print } => Api::Openapi { document: self.app.folder(&document), print },
            Api::Grpc { protos } => Api::Grpc { protos: self.app.folder(&protos) },
        })
    }
}

impl App {
    pub fn calls(&self, process: &ProcessReference) -> bool { self.resources.values().any(|request| request.try_as_process_ref() == Some(process)) }

    pub fn without_documents(&self) -> Self {
        let app = self.clone();
        let processes = app.processes.into_iter().map(|(name, process)| {
            let api = process.api.filter(|api| matches!(api, Api::Grpc { .. }));
            (name, Process { api, ..process })
        });
        Self { processes: processes.collect(), ..app }
    }
}
