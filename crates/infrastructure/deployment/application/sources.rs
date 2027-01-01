use core::num::NonZero;
use std::collections::BTreeMap;
use std::io::{self, ErrorKind};
use std::path::{Path, PathBuf};
use std::sync::Arc;

use futures::future::OptionFuture;
use futures::{StreamExt, TryStreamExt, stream};
use itertools::Itertools;
use oci_spec::image::Platform;
use secrecy::{ExposeSecret, SecretSlice};
use serde_json::Value;
use tokio::sync::OnceCell;
use zirbana::app::App;
use zirbana::app::source::{Base, BuildContext, Crate, Files, NodePackage, Package, Source};
use zirbana::declaration::Lookup;
use zirbana::errors::Site;
use zirbana::names::{self, Name};
use zirbana::project::Document;
use zirbana::reference::ProcessReference;
use zirbana::values::Expression;
use zirbana_build::{Application, Capture, Content, Development, Ecosystem, EcosystemError, Evaluation, Evaluator, Reaction, SourceError, Stages, Variable, VariableName, WorkingTree};
use zirbana_configuration::{SourceTree, Written};
use zirbana_docker::{Daemon, Docker, DockerError};
use zirbana_filesystem::Cache;
use zirbana_registry::Client;

use super::builders::Engine;
use crate::DeploymentError;
use crate::containers::pinned;
use crate::definition::values::{Suppliers, Values, plain_variables};
use crate::development::configuration::render;
use crate::host::docker::{LocalEngine, identified};
use crate::host::ownership::{NAMESPACE, WorkloadLabel};
use crate::host::paths::{EngineHome, Location};
use crate::host::{Host, Sql, each};
use crate::operator::Context;

// --- [TYPES] ---------------------------------------------------------------------------

#[derive(Default, Clone)]
pub(crate) struct BuildValues {
    pub arguments: BTreeMap<Name, BTreeMap<VariableName, String>>,
    pub secrets: BTreeMap<VariableName, SecretSlice<u8>>,
}

impl BuildValues {
    pub(crate) fn resolve<'held, S: Suppliers>(values: Values<'held>, app: &'held App, suppliers: impl Fn(&App) -> S) -> Result<Self, DeploymentError> {
        values.document.built_apps(app).into_iter().try_fold(Self::default(), |Self { mut arguments, mut secrets }, app| {
            let ([public, mounts], suppliers) = (values.build(app), suppliers(app));
            arguments.insert(app.id.name().clone(), named(plain_variables(public.resolve(&suppliers)?.variables))?);
            secrets.extend(named(mounts.contents(&suppliers)?)?);
            Ok(Self { arguments, secrets })
        })
    }
}

pub(crate) struct Sources {
    host: Host,
    document: Document,
    working: WorkingTree,
    evaluator: Evaluator,
    local: OnceCell<(Docker, Daemon)>,
    generated: BTreeMap<Name, Result<Vec<(String, String)>, DeploymentError>>,
}

impl Sources {
    pub(crate) async fn open(context: &Context<'_>, sources: &[(&App, &BuildValues)], working: impl Future<Output = Result<WorkingTree, SourceError>>) -> Result<Self, DeploymentError> {
        let (host, document, bound) = (context.host, context.document, context.run.parallel);
        let read = sources.iter().flat_map(|&(app, values)| document.built_apps(app).into_iter().map(move |app| (app, values))).unique_by(|(app, _)| app.id.clone());
        let (apps, values): (Vec<_>, BTreeMap<_, _>) = read.map(|(app, values)| (app, (app.id.name(), values))).unzip();
        let readings = EngineHome::User(&host.home).path(Location::Readings);
        let evaluator = Evaluator { cache: Cache::new(readings, host.root.clone()), namespace: NAMESPACE, .. };
        let queries = host.sql.is_none().then(|| Sql::capture(host, apps.iter().copied(), |database| database.queries.is_some()));
        let (working, queries) = tokio::join!(working, OptionFuture::from(queries));
        let (working, view) = working?.checkout(apps.iter().filter_map(|app| app.source.base()).map(ecosystem).collect()).await?;
        let view_root = fs_err::tokio::canonicalize(view.path()).await?;
        let mounted = |app: &App, id: &names::VariableName| Some(str::from_utf8(values.get(app.id.name())?.secrets.get::<str>(id.as_ref())?.expose_secret()).ok()?.to_owned());
        let tree = SourceTree { build_root: Some(&view_root), secret: Some(&mounted), ..source_tree(host, document, bound) };
        let locating = async {
            link_node_modules(host, &view_root, &apps, bound).await;
            tree.locate(apps.iter().copied()).await
        };
        let dockerfiles = document.apps.iter().filter(|app| matches!(app.source, Source::Dockerfile(_))).map(|app| app.id.name());
        let retaining = evaluator.retain(document.apps.iter().filter_map(|app| app.source.base()).map(ecosystem), dockerfiles);
        let (located, retained) = tokio::join!(locating, retaining);
        drop(retained.inspect_err(|error| tracing::warn!(%error, "could not retain build readings")));

        let host = Host { sql: queries.map(Arc::new).or_else(|| host.sql.clone()), ..host.clone() };
        let generating = each(located?, bound, async |(app, reader)| {
            let generating = async {
                let files = Box::pin(render(&host, tree, vec![(app, reader)], None)).await?.into_iter();
                let files = files
                    .flat_map(|(_, files)| files)
                    .map(|(path, text)| Ok((path.into_os_string().into_string().map_err(|path| io::Error::new(ErrorKind::InvalidFilename, path.display().to_string()))?, text)));
                files.collect::<Result<_, DeploymentError>>()
            };
            (app.id.name().clone(), generating.await)
        });
        let generated = generating.await.into_iter().collect();
        Ok(Self { host, document: document.clone(), working, evaluator, local: OnceCell::new(), generated })
    }

    pub(crate) fn tree(&self) -> impl core::fmt::Display { self.working.tree() }

    pub(crate) async fn write(&self, app: &App) -> Result<Vec<PathBuf>, DeploymentError> { Ok(place(&self.host, &self.document, [(app, self.generated(app.id.name())?.to_vec())]).await?.files) }

    pub(crate) async fn develop(
        &self,
        (app, reaction, process): (&App, Reaction, &ProcessReference),
        engine: (&Docker, &Platform),
        registry: &Client,
        values: &BuildValues,
    ) -> Result<Development, DeploymentError> {
        let image = &self.image(app, values).await?;
        let refused = || Site::from(process).key("develop").refuse("has no recipe for a development server yet. Without it, each edited version takes over once it is ready");
        (reaction != Reaction::Reload || image.reloads()).ok_or_else(refused)?;
        let evaluate = async |evaluation: Evaluation<'_>| self.evaluate(Some(engine), evaluation, values).await;
        let paths = async |capture: &Capture| Ok::<_, DeploymentError>(self.evaluator.paths(engine.0, engine.1, registry, app.id.name().as_ref(), capture).await?);
        self.working.develop(image, engine.1, reaction, evaluate, paths).await
    }

    pub(super) fn identity(&self, app: &Name) -> Result<Value, serde_json::Error> { serde_json::to_value((self.tree().to_string(), self.generated(app).ok())) }

    pub(super) fn generated(&self, app: &Name) -> Result<&[(String, String)], DeploymentError> { self.generated.get(app).map_or(Ok(&[][..]), |files| files.as_deref().map_err(DeploymentError::clone)) }

    pub(super) async fn capture(&self, app: &App, engine: Option<Engine<'_>>, values: &BuildValues) -> Result<Capture, DeploymentError> {
        let (image, engine) = (self.image(app, values).await?, engine.map(|Engine { docker, platform, .. }| (docker, platform)));
        self.working.capture(&image, async |evaluation: Evaluation<'_>| self.evaluate(engine, evaluation, values).await).await
    }

    async fn context(&self, context: &BuildContext, values: &BuildValues) -> Result<zirbana_build::BuildContext, DeploymentError> {
        Ok(match context {
            BuildContext::App(used) => {
                let used = self.document.apps.find(used).ok_or_else(|| DockerError::missing(used))?;
                match &used.source {
                    Source::Image(source) => zirbana_build::BuildContext::Image(pinned(&source.reference)),
                    Source::Base(_) | Source::Files(_) | Source::Dockerfile(_) => zirbana_build::BuildContext::App(Box::new(Box::pin(self.image(used, values)).await?)),
                }
            }
            BuildContext::Folder(folder) => zirbana_build::BuildContext::Folder(folder.to_path_buf()),
            BuildContext::Image(image) => zirbana_build::BuildContext::Image(pinned(image)),
        })
    }

    async fn image(&self, app: &App, values: &BuildValues) -> Result<zirbana_build::Image, DeploymentError> {
        let backend = self.document.backend.to_string();
        let arguments = values.arguments.get(app.id.name()).cloned().unwrap_or_default();
        let application = |base| application(backend.clone(), base, &arguments);
        let content = match &app.source {
            Source::Image(source) => return Err(DockerError::missing(&source.reference).into()),
            Source::Base(base) => Content::Application(application(base)?),
            Source::Files(Files { folder, from: Some(base) }) => Content::Application(Application { static_files: Some(folder.to_path_buf()), ..application(base)? }),
            Source::Files(Files { folder, from: None }) => Content::Files(folder.to_path_buf()),
            Source::Dockerfile(source) => Content::Dockerfile(zirbana_build::Dockerfile {
                path: source.path.to_path_buf(),
                context: source.context.as_ref().map(|context| context.to_path_buf()),
                contexts: stream::iter(&source.contexts).then(async |(name, context)| Ok::<_, DeploymentError>((name.to_string(), self.context(context, values).await?))).try_collect().await?,
                target: source.target.clone(),
                develop: source.develop.as_ref().map(|develop| zirbana_build::DevelopmentStage {
                    target: develop.target.clone(),
                    sync: develop.sync.iter().map(|(folder, place)| (folder.to_path_buf(), place.to_string())).collect(),
                }),
                variables: variables(&arguments, &source.secrets)?,
            }),
        };
        let labels = BTreeMap::from([(NAMESPACE.key(WorkloadLabel::Backend), backend)]);
        Ok(zirbana_build::Image { content, generated: self.generated(app.id.name())?.iter().cloned().collect(), labels })
    }

    async fn evaluate(&self, engine: Option<(&Docker, &Platform)>, evaluation: Evaluation<'_>, BuildValues { secrets, .. }: &BuildValues) -> Result<Vec<u8>, DeploymentError> {
        let local = async || Ok::<_, DeploymentError>(identified(LocalEngine::find(EngineHome::User(&self.host.home))?.connect().await?).await?);
        let (docker, platform) = match engine {
            Some(engine) => engine,
            None => self.local.get_or_try_init(local).await.map(|(docker, daemon)| (docker, &daemon.platform))?,
        };
        Ok(self.evaluator.run(docker, platform, evaluation, secrets).await?)
    }
}

// --- [OPERATIONS] ----------------------------------------------------------------------

pub(crate) fn source_tree<'tree>(host: &'tree Host, document: &'tree Document, bound: NonZero<usize>) -> SourceTree<'tree> {
    SourceTree { root: &host.root, document, path: Some(&host.path), bound: Some(bound), .. }
}

pub(crate) fn discovery_secrets(app: &App) -> bool { SourceTree::reader_secrets(app).next().is_some() }

pub(crate) async fn place<'app>(host: &Host, document: &Document, files: impl IntoIterator<Item = (&'app App, Vec<(impl AsRef<Path>, String)>)>) -> Result<Written, DeploymentError> {
    let written = SourceTree { root: &host.root, document, .. }.write(files).await?;
    written.removed.iter().for_each(|path| tracing::info!(path = %path.display(), "removed the generated file that no app needs"));
    written.kept.iter().for_each(|path| tracing::warn!(path = %path.display(), "no app needs the file generated here, and what your team changed or added stays"));
    Ok(written)
}

fn named<T>(values: impl IntoIterator<Item = (String, T)>) -> Result<BTreeMap<VariableName, T>, EcosystemError> { values.into_iter().map(|(name, value)| Ok((name.parse()?, value))).collect() }

async fn link_node_modules(host: &Host, view: &Path, apps: &[&App], bound: NonZero<usize>) {
    let packages = apps.iter().filter_map(|app| match app.source.base() {
        Some(Base::Node(node)) => Some(&*node.package.path),
        _ => None,
    });
    let workspace = host.workspace();
    let link = async |directory: &Path| {
        let (folder, original) = (view.join(directory), workspace.join(directory));
        let installed = original.join("node_modules");
        let same_package = async {
            let manifest = |root: &Path| fs_err::tokio::read(root.join("package.json"));
            matches!(tokio::join!(manifest(&folder), manifest(&original)), (Ok(captured), Ok(current)) if captured == current)
        };
        let available = fs_err::tokio::metadata(&installed).await.is_ok_and(|entry| entry.is_dir())
            && fs_err::tokio::canonicalize(&folder).await.is_ok_and(|target| target.starts_with(view))
            && (workspace == host.root || same_package.await);
        let linking = async { fs_err::tokio::symlink(std::path::absolute(&installed)?, folder.join("node_modules")).await };
        if available
            && let Err(error) = linking.await
            && error.kind() != ErrorKind::AlreadyExists
        {
            tracing::warn!(path = %folder.display(), %error, "could not link node_modules for configuration discovery");
        }
    };
    stream::iter(packages.flat_map(Path::ancestors).unique()).for_each_concurrent(bound.get(), link).await;
}

fn ecosystem(base: &Base) -> Ecosystem {
    match base {
        Base::Node(NodePackage { package: Package { path, .. }, include_workspace_root }) => Ecosystem::Node { folder: path.to_path_buf(), include_workspace_root: *include_workspace_root },
        Base::Python(Package { path, .. }) => Ecosystem::Python { folder: path.to_path_buf() },
        Base::Rust(Crate { package: Package { path, .. }, bin }) => Ecosystem::Rust { folder: path.to_path_buf(), binary: bin.as_ref().map(ToString::to_string) },
        Base::Dotnet(Package { path, .. }) => Ecosystem::Dotnet { project: path.to_path_buf() },
    }
}

fn application(project: String, base: &Base, arguments: &BTreeMap<VariableName, String>) -> Result<Application, EcosystemError> {
    let Package { build, inputs, cache, secrets, images, packages, .. } = base.package();
    Ok(Application {
        project,
        ecosystem: ecosystem(base),
        command: build.clone(),
        inputs: inputs.as_ref().map(|inputs| inputs.iter().map(|path| path.to_path_buf()).collect()),
        cache: cache.iter().map(|folder| folder.to_path_buf()).collect(),
        variables: variables(arguments, secrets)?,
        images: images.as_ref().map(|images| Box::new(Stages { builder: pinned(&images.builder), runtime: pinned(&images.runtime) })),
        packages: packages.as_ref().map_or_default(|packages| Stages { builder: packages.builder.iter().cloned().collect(), runtime: packages.runtime.iter().cloned().collect() }),
        ..
    })
}

fn variables(arguments: &BTreeMap<VariableName, String>, secrets: &BTreeMap<names::VariableName, Expression>) -> Result<BTreeMap<VariableName, Variable>, EcosystemError> {
    let arguments = arguments.iter().map(|(name, value)| Ok((name.clone(), Variable::Argument(value.clone()))));
    arguments.chain(secrets.keys().map(|id| Ok((id.as_ref().parse()?, Variable::Secret)))).collect()
}
