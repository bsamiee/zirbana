use std::collections::BTreeSet;
use std::path::{Path, PathBuf};

use futures::future::{OptionFuture, join_all};
use itertools::Itertools;
use nonempty_collections::NEVec;
use zirbana::app::App;
use zirbana::reference::{Address, ProcessReference};

use crate::access::{Access, Client, Library};
use crate::descriptions::{Calls, Interface};
use crate::discovery::{SourceTree, Workspace};
use crate::errors::{ProjectError, RenderError, RenderErrors};
use crate::queries::Query;
use crate::{csharp, python, rust, typescript};

// --- [TYPES] ---------------------------------------------------------------------------

pub(crate) type Files = Result<Vec<(PathBuf, String)>, NEVec<RenderError>>;

// --- [LANGUAGES]

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Language {
    TypeScript,
    JavaScript,
    Python,
    Rust,
    CSharp,
}

impl Language {
    pub fn library(self) -> Vec<(&'static str, String)> { (self.layout().sources)() }

    pub(crate) const fn layout(self) -> &'static Layout {
        match self {
            Self::TypeScript | Self::JavaScript => &typescript::LAYOUT,
            Self::Python => &python::LAYOUT,
            Self::Rust => &rust::LAYOUT,
            Self::CSharp => &csharp::LAYOUT,
        }
    }
}

pub(crate) struct Layout {
    pub(crate) folder: &'static str,
    pub(crate) reader: &'static str,
    pub(crate) library: &'static str,
    pub(crate) copies_fixtures: bool,
    pub(crate) sources: fn() -> Vec<(&'static str, String)>,
    pub(crate) render: fn(&Access<'_>) -> Vec<Files>,
}

// --- [READERS]

#[derive(Debug, Clone, Copy)]
pub struct Inputs<'read> {
    pub queries: &'read [Query<'read>] = &[],
    pub interfaces: Option<&'read [(ProcessReference, Result<Interface, ProjectError>)]> = None,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Reader {
    pub path: PathBuf,
    pub language: Language,
    pub library: Library = Library::Embedded,
    pub features: BTreeSet<String> = BTreeSet::new(),
    pub incomplete_config: Option<PathBuf> = None,
}

impl Reader {
    pub(crate) fn within(parent: &Path, language: Language, features: impl IntoIterator<Item = String>) -> Self {
        let (layout, features) = (language.layout(), features.into_iter().collect::<BTreeSet<_>>());
        let library = if features.contains(layout.library) { Library::Referenced } else { Library::Embedded };
        Self { path: parent.join(layout.folder).join(layout.reader), language, library, features, .. }
    }
}

// --- [OPERATIONS] ----------------------------------------------------------------------

impl SourceTree<'_> {
    pub async fn render<'app>(
        &self,
        readers: impl IntoIterator<Item = (&'app App, Result<Reader, ProjectError>)>,
        Inputs { queries, interfaces }: Inputs<'_>,
    ) -> Result<Vec<(&'app App, Vec<(PathBuf, String)>)>, RenderErrors> {
        let (workspace, readers) = (&self.workspace(self.root.to_owned()), readers.into_iter().collect_vec());
        let is_called = |process: &ProcessReference| readers.iter().any(|(app, _)| app.calls(process));
        let called = OptionFuture::from(interfaces.is_none().then(|| self.interfaces(is_called))).await.unwrap_or_default();
        let interfaces = interfaces.unwrap_or(&called);
        let undescribed = interfaces.iter().filter_map(|(process, interface)| Some((Address::from(process), interface.as_ref().err()?.clone().into())));
        let rendering = readers.into_iter().map(async |(app, reader)| {
            let (files, refusals) = match reader {
                Ok(reader) => self.files(workspace, (app, &reader), queries, interfaces).await,
                Err(error) => (Vec::new(), vec![error.into()]),
            };
            ((app, files), refusals.into_iter().map(|refusal| (Address::from(&app.id), refusal)).collect::<Vec<_>>())
        });
        let (files, refused): (Vec<_>, Vec<_>) = join_all(rendering).await.into_iter().unzip();
        NEVec::try_from_vec(undescribed.chain(refused.into_iter().flatten()).collect()).map_or(Ok(files), |refusals| Err(RenderErrors(refusals)))
    }

    async fn files(
        &self,
        workspace: &Workspace<'_>,
        (app, reader): (&App, &Reader),
        queries: &[Query<'_>],
        interfaces: &[(ProcessReference, Result<Interface, ProjectError>)],
    ) -> (Vec<(PathBuf, String)>, Vec<RenderError>) {
        let project = app.source.base().map(|base| base.package().path.clone()).or_else(|| app.source.folder());
        let project = &project.map_or_else(|| workspace.root.clone(), |project| workspace.root.join(&*project));
        let called = app.resources.iter().filter_map(|(key, request)| {
            let (process, interface) = interfaces.iter().find(|(process, _)| request.try_as_process_ref() == Some(process))?;
            Some((key, process, &interface.as_ref().ok()?.calls))
        });
        let generating = called.map(async |(key, process, calls)| {
            let stubs = async {
                match calls {
                    Calls::OpenApi(_) => Ok(Vec::new()),
                    Calls::Grpc(protos) => workspace.stubs(project, reader, protos, &self.build_secrets(app, project)?).await,
                }
            };
            stubs.await.map(|stubs| Client { key, process, calls, stubs }).map_err(|error| error.within(&workspace.root).into())
        });
        let (clients, failed): (Vec<_>, Vec<RenderError>) = join_all(generating).await.into_iter().partition_result();
        let parts = (reader.language.layout().render)(&Access::new(self.document, app, reader, queries, clients));
        let (files, refused): (Vec<_>, Vec<_>) = parts.into_iter().partition_result();
        (files.into_iter().flatten().collect(), failed.into_iter().chain(refused.into_iter().flatten()).collect())
    }
}
