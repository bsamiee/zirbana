use core::{iter, pin::pin};
use std::collections::{BTreeMap, BTreeSet};
use std::path::{Path, PathBuf};
use std::process::Command;

use futures::future::join_all;
use futures::{StreamExt, TryStreamExt, stream};
use globset::GlobBuilder;
use itertools::Itertools;
use serde::Deserialize;
use serde_json::{Map, Value};
use tempfile::TempDir;
use tokio::task::spawn_blocking;
use walkdir::WalkDir;
use zirbana::{app::App, decoding::read};
use zirbana_filesystem::existing;

use super::{Workspace, diagnostic};
use crate::access::Library;
use crate::csharp::LAYOUT;
use crate::errors::{ProjectError, inaccessible, refused};
use crate::reader::{Language, Reader};

// --- [VALUES] --------------------------------------------------------------------------

const LIBRARIES: [&str; 2] = ["Zirbana", "Zirbana.Engine"];
const ASSEMBLY: &str = "Zirbana.dll";
const GRPC_PACKAGES: [&str; 3] = ["Google.Protobuf", "Grpc.Net.Client", "Grpc.Tools"];

// --- [TYPES] ---------------------------------------------------------------------------

#[derive(Deserialize)]
#[serde(rename_all = "PascalCase")]
struct Evaluation {
    properties: Properties,
    items: Items,
}

#[derive(Deserialize)]
#[serde(rename_all = "PascalCase")]
struct Resolution<Resolved> {
    properties: Resolved,
}

#[derive(Deserialize)]
struct ProtoCompiler {
    #[serde(rename = "Protobuf_ProtocFullPath")]
    program: PathBuf,
    #[serde(rename = "gRPC_PluginFullPath")]
    plugin: PathBuf,
}

#[derive(Deserialize)]
struct Properties {
    #[serde(rename = "TargetFramework")]
    framework: String,
    #[serde(rename = "TargetFrameworks")]
    frameworks: String,
    #[serde(default, rename = "ProjectAssetsFile")]
    assets: PathBuf,
}

#[derive(Deserialize)]
#[serde(rename_all = "PascalCase")]
struct Items {
    #[serde(default)]
    compile: Vec<CompileItem>,
    #[serde(default, rename = "MSBuildItemGlob")]
    globs: Vec<CompileGlob>,
    #[serde(default, rename = "PackageReference")]
    packages: Vec<Reference>,
    #[serde(default, rename = "ProjectReference")]
    projects: Vec<Reference>,
}

impl Items {
    fn has_library(&self, is_visible: fn(&Reference) -> bool) -> bool {
        let packages = self.packages.iter().map(|package| (&package.identity, package));
        let projects = self.projects.iter().map(|project| (&project.filename, project));
        iter::chain(packages, projects).any(|(name, reference)| is_visible(reference) && LIBRARIES.iter().any(|library| name.eq_ignore_ascii_case(library)))
    }
}

#[derive(Deserialize)]
#[serde(rename_all = "PascalCase")]
struct Reference {
    identity: String,
    filename: String,
    #[serde(default)]
    full_path: PathBuf,
    #[serde(default)]
    private_assets: String,
}

impl Reference {
    fn is_passed_on(&self) -> bool { !self.private_assets.split(';').any(|asset| ["all", "compile"].iter().any(|kind| asset.trim().eq_ignore_ascii_case(kind))) }
}

#[derive(Default, Deserialize)]
struct Restoration {
    targets: BTreeMap<String, BTreeMap<String, RestoredLibrary>>,
}

impl Restoration {
    async fn read(assets: &Path) -> Result<Self, ProjectError> {
        let text = existing(fs_err::tokio::read(assets).await).map_err(inaccessible(assets))?;
        text.map_or_else(|| Ok(Self::default()), |text| read(&text).map_err(|error| refused(assets, format_args!("holds no restored packages: {error}"))))
    }
}

#[derive(Deserialize)]
struct RestoredLibrary {
    #[serde(default)]
    compile: Map<String, Value>,
}

#[derive(Deserialize)]
#[serde(rename_all = "PascalCase")]
struct CompileItem {
    full_path: PathBuf,
}

#[derive(Default, Deserialize)]
#[serde(default, rename_all = "PascalCase")]
struct CompileGlob {
    include: String,
    exclude: String,
    remove: String,
}

impl CompileGlob {
    fn includes(&self, folder: &Path, path: &Path) -> bool {
        let matches = |list: &str| {
            list.split(';').map(str::trim).filter(|pattern| !pattern.is_empty()).any(|pattern| {
                let spec = PathBuf::from(globset::escape(&pattern.replace('\\', "/")).replace("[*]", "*").replace("[?]", "?"));
                let glob = spec.normalize_lexically().ok().or_else(|| Path::new(&globset::escape(folder.to_str()?)).join(&spec).normalize_lexically().ok());
                glob.as_deref().and_then(Path::to_str).is_some_and(|glob| {
                    let candidate = if Path::new(glob).is_absolute() { path } else { path.strip_prefix(folder).unwrap_or(path) };
                    GlobBuilder::new(glob).literal_separator(true).case_insensitive(true).build().is_ok_and(|glob| glob.compile_matcher().is_match(candidate))
                })
            })
        };
        matches(&self.include) && !matches(&self.exclude) && !matches(&self.remove)
    }
}

// --- [OPERATIONS] ----------------------------------------------------------------------

pub(super) async fn locate(workspace: &Workspace<'_>, project: &Path, environment: &[(&str, &str)], app: &App) -> Result<Reader, ProjectError> {
    let is_project = fs_err::tokio::metadata(project).await.map_err(inaccessible(project))?.is_file() && project.extension().is_some_and(|ext| ext.eq_ignore_ascii_case("csproj"));
    is_project.then_some(()).ok_or_else(|| refused(project, "is no C# project file. Name the `.csproj` itself"))?;
    let folder = project.parent().unwrap_or(project);
    let paths = LAYOUT.files(app).map(|name| folder.join(LAYOUT.folder).join(name));
    let files = stream::iter(paths).then(async |path| match existing(fs_err::tokio::canonicalize(&path).await) {
        Ok(actual) => Ok((path, actual)),
        Err(error) => Err(inaccessible(&path)(error)),
    });
    let files = files.try_collect::<Vec<_>>().await?;

    let evaluated = evaluate(workspace, project, None, environment).await?;
    let frameworks = evaluated.properties.frameworks.split(';').map(str::trim).filter(|name| !name.is_empty() && evaluated.properties.framework.trim().is_empty());
    let evaluations = join_all(frameworks.unique().map(|name| evaluate(workspace, project, Some(name), environment))).await;
    let readings = evaluations.is_empty().then_some(Ok(evaluated)).into_iter().chain(evaluations);
    let referenced_everywhere = stream::iter(readings).try_fold(true, async |referenced, evaluation| {
        let excluded = pin!(stream::iter(&files).filter_map(async |(path, actual)| (!compiles(&evaluation, folder, path, actual.as_deref()).await).then_some(path))).next().await;
        excluded.map_or(Ok(()), |path| {
            let framework = &evaluation.properties.framework;
            Err(refused(project, format_args!("excludes `{}` from C# compilation {}", path.display(), diagnostic(environment, format_args!("for {framework}")))))
        })?;
        Ok(referenced && references_library(workspace, &evaluation, environment).await?)
    });
    Ok(Reader::within(folder, Language::CSharp, if referenced_everywhere.await? { Library::Referenced } else { Library::Embedded }))
}

async fn references_library(workspace: &Workspace<'_>, Evaluation { properties, items }: &Evaluation, environment: &[(&str, &str)]) -> Result<bool, ProjectError> {
    if items.has_library(|_| true) {
        return Ok(true);
    }
    match Restoration::read(&properties.assets).await?.targets.get(&properties.framework) {
        Some(libraries) => Ok(libraries.values().flat_map(|library| library.compile.keys()).any(|file| Path::new(file).ends_with(ASSEMBLY))),
        None => passes_on_library(workspace, items, environment).await,
    }
}

async fn passes_on_library(workspace: &Workspace<'_>, items: &Items, environment: &[(&str, &str)]) -> Result<bool, ProjectError> {
    let direct = items.projects.iter().map(|project| project.full_path.clone()).collect_vec();
    let levels = stream::try_unfold((direct, BTreeSet::new()), async |(pending, mut visited)| {
        let projects = pending.into_iter().filter(|project| visited.insert(project.clone())).collect_vec();
        let evaluations = join_all(projects.iter().map(|project| evaluate(workspace, project, None, environment))).await.into_iter().collect::<Result<Vec<_>, _>>()?;
        let is_passed_on = evaluations.iter().any(|evaluation| evaluation.items.has_library(Reference::is_passed_on));
        let pending = evaluations.into_iter().flat_map(|evaluation| evaluation.items.projects).filter(Reference::is_passed_on).map(|project| project.full_path).collect_vec();
        Ok::<_, ProjectError>((!projects.is_empty()).then_some((is_passed_on, (pending, visited))))
    });
    levels.try_any(async |is_passed_on| is_passed_on).await
}

async fn evaluate(workspace: &Workspace<'_>, project: &Path, framework: Option<&str>, environment: &[(&str, &str)]) -> Result<Evaluation, ProjectError> {
    let mut command = msbuild(project, framework);
    command.args(["-getProperty:TargetFramework,TargetFrameworks,ProjectAssetsFile", "-p:MSBuildProvideItemGlobs=Compile", "-getItem:Compile,MSBuildItemGlob,PackageReference,ProjectReference"]);
    workspace.evaluate(command, project, "MSBuild", environment).await
}

fn msbuild(project: &Path, framework: Option<&str>) -> Command {
    let mut command = Command::new("dotnet");
    command.current_dir(project.parent().unwrap_or(project)).arg("msbuild").arg(project).env("DOTNET_NOLOGO", "1");
    command.args(["-nologo", "-nodeReuse:false", "-verbosity:quiet"]).args(framework.map(|framework| format!("-p:TargetFramework={framework}")));
    command
}

async fn compiles(Evaluation { items, .. }: &Evaluation, folder: &Path, path: &Path, actual: Option<&Path>) -> bool {
    items.compile.iter().any(|item| item.full_path.normalize_lexically().is_ok_and(|item| item == path))
        || match actual {
            None => items.globs.iter().any(|glob| glob.includes(folder, path)),
            Some(actual) => stream::iter(&items.compile).any(async |item| fs_err::tokio::canonicalize(&item.full_path).await.is_ok_and(|resolved| resolved == actual)).await,
        }
}

// --- [GRPC]

pub(super) async fn compile_protos(
    workspace: &Workspace<'_>,
    project: &Path,
    arguments: &[String],
    descriptors: &[u8],
    environment: &[(&str, &str)],
) -> Result<BTreeMap<PathBuf, String>, ProjectError> {
    let mut restoring = msbuild(project, None);
    restoring.args(["-target:Restore", "-getProperty:TargetFramework,TargetFrameworks,ProjectAssetsFile"]);
    let Resolution { properties: Properties { framework, frameworks, assets } } = workspace.evaluate(restoring, project, "MSBuild", environment).await?;
    let framework = iter::once(framework.as_str()).chain(frameworks.split(';')).map(str::trim).find(|name| !name.is_empty()).unwrap_or_default();
    let restored = Restoration::read(&assets).await?;
    let packages = restored.targets.get(framework).into_iter().flat_map(BTreeMap::keys).filter_map(|library| library.split('/').next()).collect_vec();
    let missing = GRPC_PACKAGES.iter().filter(|needed| !packages.iter().any(|package| package.eq_ignore_ascii_case(needed))).map(|package| format!("`{package}`")).collect_vec();
    missing.is_empty().ok_or_else(|| refused(project, format_args!("needs {} among its packages, for the client of a gRPC process", missing.iter().format(" and "))))?;

    let mut resolving = msbuild(project, Some(framework));
    resolving.args(["-target:Protobuf_ResolvePlatform", "-getProperty:Protobuf_ProtocFullPath,gRPC_PluginFullPath"]);
    let Resolution { properties: ProtoCompiler { program, plugin } } = workspace.evaluate(resolving, project, "MSBuild", environment).await?;
    let output = TempDir::new().map_err(inaccessible(project))?;
    let mut compiling = Command::new(program);
    compiling.current_dir(output.path()).args(arguments).arg(format!("--plugin=protoc-gen-grpc={}", plugin.display()));
    workspace.run(compiling, descriptors, project, "protoc", &[]).await?;
    let reading = spawn_blocking(move || {
        let files = WalkDir::new(output.path()).into_iter().filter_ok(|entry| entry.file_type().is_file()).map(|entry| {
            let file = entry.map_err(|error| inaccessible(output.path())(error.into()))?.into_path();
            let text = fs_err::read_to_string(&file).map_err(inaccessible(&file))?;
            Ok((file.strip_prefix(output.path()).unwrap_or(&file).to_owned(), text))
        });
        files.collect()
    });
    reading.await.unwrap_or_else(|stopped| Err(inaccessible(project)(stopped.into())))
}
