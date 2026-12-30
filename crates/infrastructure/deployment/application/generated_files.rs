use core::num::NonZero;
use std::collections::HashMap;
use std::path::PathBuf;

use itertools::Itertools;
use nonempty_collections::{IntoNonEmptyIterator, NEVec, NonEmptyIterator};
use zirbana::app::App;
use zirbana::names::Name;
use zirbana::project::Document;
use zirbana::reference::{ProcessReference, Segment};
use zirbana_configuration::queries::Query;
use zirbana_configuration::{Inputs, Interface, Reader, SourceTree, Toolchain, Written};

use crate::host::Host;
use crate::{DeploymentError, FailureClass};

// --- [TYPES] ---------------------------------------------------------------------------

pub(crate) struct Readings<'app> {
    pub queries: HashMap<&'app Name, Vec<Query<'app>>>,
    pub interfaces: Vec<(ProcessReference, Interface)>,
    pub stubs: HashMap<&'app Name, Vec<(ProcessReference, Vec<(PathBuf, String)>)>>,
}

// --- [OPERATIONS] ----------------------------------------------------------------------

pub(crate) fn source_tree(host: &Host, bound: NonZero<usize>) -> SourceTree<'_> {
    SourceTree { root: &host.root, toolchain: Toolchain { path: Some(&host.path), compiler_root: Some(&host.root) }, bound: Some(bound), .. }
}

pub(crate) fn discovery_secrets(app: &App) -> bool { SourceTree::reader_secrets(app).next().is_some() }

pub(crate) fn render<'app>(
    document: &Document,
    readers: &[(&'app App, &Reader)],
    Readings { queries, interfaces, stubs }: &Readings<'app>,
) -> Result<Vec<(&'app App, PathBuf, String)>, DeploymentError> {
    let rendered = readers.iter().map(|&(app, reader)| {
        let (queries, stubs) = (queries.get(app.id.name()).map_or(&[][..], Vec::as_slice), stubs.get(app.id.name()).map_or(&[][..], Vec::as_slice));
        let files = reader.render(document, app, Inputs { queries, interfaces, stubs });
        files.map(|files| files.into_iter().map(move |(path, text)| (app, path, text))).map_err(|refusals| {
            let failures = refusals.into_nonempty_iter().map(|refusal| DeploymentError::foreign(FailureClass::Refused, refusal));
            DeploymentError::from(failures.collect::<NEVec<_>>()).at(Segment::App(app.id.name().clone()))
        })
    });
    let (files, unrendered): (Vec<_>, Vec<_>) = rendered.partition_result();
    DeploymentError::all(unrendered).map(|()| files.into_iter().flatten().collect())
}

pub(crate) async fn place<'app>(host: &Host, declared: &[App], files: impl IntoIterator<Item = (&'app App, PathBuf, String)>) -> Result<Written, DeploymentError> {
    let writing = SourceTree { root: &host.root, .. }.write(declared, files.into_iter().map(|(app, path, text)| (app.id.name(), path, text))).await;
    let written = writing.map_err(|refusals| {
        let failures = refusals.into_nonempty_iter().map(|(app, error)| match app {
            Some(app) => DeploymentError::from((app, error)),
            None => error.into(),
        });
        DeploymentError::from(failures.collect::<NEVec<_>>())
    })?;
    written.removed.iter().for_each(|path| tracing::info!(path = %path.display(), "removed the generated file that no app needs"));
    written.kept.iter().for_each(|path| tracing::warn!(path = %path.display(), "no app needs the file generated here, and what your team changed or added stays"));
    Ok(written)
}
