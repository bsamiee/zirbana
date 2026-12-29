use core::pin::pin;
use std::collections::{BTreeMap, BTreeSet};
use std::path::{Path, PathBuf};
use std::process::Command;

use futures::{StreamExt, TryStreamExt, future::join_all, stream};
use globset::GlobBuilder;
use itertools::Itertools;
use serde::Deserialize;
use serde_json::Value;
use zirbana::{app::App, decoding::read};
use zirbana_filesystem::existing;

use super::{Library, Reader, Target, Workspace, diagnostic};
use crate::errors::{ProjectError, inaccessible, refused};

// --- [VALUES] --------------------------------------------------------------------------

const LIBRARIES: [&str; 2] = ["Zirbana", "Zirbana.Engine"];

// --- [TYPES] ---------------------------------------------------------------------------

#[derive(Deserialize)]
#[serde(rename_all = "PascalCase")]
struct Evaluation {
    properties: Properties,
    items: Items,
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
    fn name_library(&self, is_visible: fn(&Reference) -> bool) -> bool {
        let packages = self.packages.iter().filter(|package| is_visible(package)).map(|package| &package.identity);
        let mut names = packages.chain(self.projects.iter().filter(|project| is_visible(project)).map(|project| &project.filename));
        names.any(|name| is_library(name))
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
struct RestoredAssets {
    targets: BTreeMap<String, BTreeMap<String, Value>>,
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
                let spec = PathBuf::from(escape_pattern(&pattern.replace('\\', "/")));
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
    let folder = project.parent().filter(|path| !path.as_os_str().is_empty()).unwrap_or_else(|| Path::new("."));
    let paths = Target::CSharp.files(app).map(|name| folder.join(Target::CSharp.layout().folder).join(name));
    let files = stream::iter(paths)
        .then(async |path| match existing(fs_err::tokio::canonicalize(&path).await) {
            Ok(actual) => Ok((path, actual)),
            Err(error) => Err(inaccessible(&path)(error)),
        })
        .try_collect::<Vec<_>>()
        .await?;

    let evaluated = evaluate(workspace, folder, project, None, environment).await?;
    let frameworks = evaluated.properties.frameworks.split(';').map(str::trim).filter(|name| !name.is_empty() && evaluated.properties.framework.trim().is_empty());
    let evaluations = join_all(frameworks.unique().map(|name| evaluate(workspace, folder, project, Some(name), environment))).await;
    let readings = evaluations.is_empty().then_some(Ok(evaluated)).into_iter().chain(evaluations);
    let referenced_everywhere = stream::iter(readings)
        .try_fold(true, async |referenced, evaluation| {
            let excluded = pin!(stream::iter(&files).filter_map(async |(path, actual)| (!compiles(&evaluation, folder, path, actual.as_deref()).await).then_some(path))).next().await;
            excluded.map_or(Ok(()), |path| {
                let framework = &evaluation.properties.framework;
                Err(refused(project, format_args!("excludes `{}` from C# compilation {}", path.display(), diagnostic(environment, format_args!("for {framework}")))))
            })?;
            Ok(referenced && reaches_library(workspace, &evaluation, environment).await)
        })
        .await?;
    Ok(Reader::within(folder, Target::CSharp, if referenced_everywhere { Library::Referenced } else { Library::Embedded }))
}

async fn reaches_library(workspace: &Workspace<'_>, Evaluation { properties, items }: &Evaluation, environment: &[(&str, &str)]) -> bool {
    let assets = fs_err::tokio::read(&properties.assets).await.ok();
    let restored = assets.and_then(|text| read::<RestoredAssets>(&text).ok()).unwrap_or_default();
    let is_restored = restored.targets.get(&properties.framework).is_some_and(|libraries| libraries.keys().any(|library| library.split('/').next().is_some_and(is_library)));
    let mut visited = BTreeSet::new();
    let mut is_reached = is_restored || items.name_library(|_| true);
    let mut pending = items.projects.iter().map(|project| project.full_path.clone()).collect_vec();
    while !is_reached && !pending.is_empty() {
        let projects = pending.into_iter().filter(|project| visited.insert(project.clone())).collect_vec();
        let evaluations = join_all(projects.iter().map(|project| evaluate(workspace, project.parent().unwrap_or(project), project, None, environment))).await;
        let evaluations = evaluations.into_iter().flatten().collect_vec();
        is_reached = evaluations.iter().any(|evaluation| evaluation.items.name_library(Reference::is_passed_on));
        pending = evaluations.into_iter().flat_map(|evaluation| evaluation.items.projects).filter(Reference::is_passed_on).map(|project| project.full_path).collect();
    }
    is_reached
}

fn is_library(name: &str) -> bool { LIBRARIES.iter().any(|library| name.eq_ignore_ascii_case(library)) }

async fn evaluate(workspace: &Workspace<'_>, folder: &Path, project: &Path, framework: Option<&str>, environment: &[(&str, &str)]) -> Result<Evaluation, ProjectError> {
    let mut command = Command::new("dotnet");
    command
        .current_dir(folder)
        .arg("msbuild")
        .arg(project)
        .env("DOTNET_NOLOGO", "1")
        .args([
            "-nologo",
            "-nodeReuse:false",
            "-verbosity:quiet",
            "-getProperty:TargetFramework,TargetFrameworks,ProjectAssetsFile",
            "-p:MSBuildProvideItemGlobs=Compile",
            "-getItem:Compile,MSBuildItemGlob,PackageReference,ProjectReference",
        ])
        .args(framework.map(|framework| format!("-p:TargetFramework={framework}")));
    workspace.evaluate(command, project, "MSBuild", environment).await
}

async fn compiles(Evaluation { items, .. }: &Evaluation, folder: &Path, path: &Path, actual: Option<&Path>) -> bool {
    items.compile.iter().any(|item| item.full_path.normalize_lexically().is_ok_and(|item| item == path))
        || match actual {
            None => items.globs.iter().any(|glob| glob.includes(folder, path)),
            Some(actual) => stream::iter(&items.compile).any(async |item| fs_err::tokio::canonicalize(&item.full_path).await.is_ok_and(|resolved| resolved == actual)).await,
        }
}

fn escape_pattern(pattern: &str) -> String {
    pattern
        .split_inclusive(['*', '?'])
        .map(|part| match part.split_at_checked(part.len().saturating_sub(1)) {
            Some((literal, wildcard @ ("*" | "?"))) => format!("{}{wildcard}", globset::escape(literal)),
            _ => globset::escape(part),
        })
        .collect()
}
