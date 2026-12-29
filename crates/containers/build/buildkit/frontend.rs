use std::collections::HashMap;

use bollard_buildkit_proto::moby::buildkit::v1::frontend::SolveRequest;
use bollard_buildkit_proto::pb::Definition;
use zirbana_registry::{sha256, tagged};

use super::llb;
use crate::capture::Build;
use crate::image::ImageDefinition;
use crate::image::dockerfile::BUILD_CONTEXT;

// --- [TYPES] ---------------------------------------------------------------------------

pub(super) struct Frontend {
    pub(super) options: HashMap<String, String>,
    inputs: HashMap<String, Definition>,
}

impl Frontend {
    pub(super) fn new(definition: &ImageDefinition, build: &Build<'_>, session: &str, options: impl IntoIterator<Item = (String, String)>) -> Self {
        let ImageDefinition { dockerfile, frontend, arguments, labels, .. } = definition;
        let shared_key = tagged(build.repository, sha256(dockerfile.as_bytes()).digest()).whole();
        let (context, filename, selection) = match frontend {
            Some(frontend) => {
                let target = frontend.target.clone().map(|target| ("target".to_owned(), target));
                ("context", frontend.filename.as_str(), [Some(("filename".to_owned(), frontend.filename.clone())), target])
            }
            None => (BUILD_CONTEXT, "Dockerfile", [Some((format!("context:{BUILD_CONTEXT}"), format!("input:{BUILD_CONTEXT}"))), None]),
        };
        let arguments = arguments.iter().map(|(argument, value)| (format!("build-arg:{argument}"), value.clone()));
        let labels = labels.iter().map(|(label, value)| (format!("label:{label}"), value.clone()));
        let recipe = llb::file(format!("/{filename}"), dockerfile.as_bytes().to_vec());
        Self {
            options: options.into_iter().chain(selection.into_iter().flatten()).chain(arguments).chain(labels).collect(),
            inputs: HashMap::from([("dockerfile".to_owned(), recipe), (context.to_owned(), llb::local(BUILD_CONTEXT, session, &shared_key))]),
        }
    }

    pub(super) fn request(&self, stage: Option<&str>) -> SolveRequest {
        let target = stage.map(|stage| ("target".to_owned(), stage.to_owned()));
        SolveRequest { frontend: "dockerfile.v0".to_owned(), frontend_opt: self.options.clone().into_iter().chain(target).collect(), frontend_inputs: self.inputs.clone(), ..SolveRequest::default() }
    }
}
