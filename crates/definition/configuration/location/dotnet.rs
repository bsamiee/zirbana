use std::io::ErrorKind;
use std::path::{Path, PathBuf};
use std::process::Command;

use futures::future::join_all;
use globset::GlobBuilder;
use itertools::Itertools;
use serde::Deserialize;
use tokio::sync::Semaphore;

use super::{GeneratedFile, Library, Target, Toolchain, decode, run};
use crate::csharp;
use crate::errors::{ProjectError, refused, unread};

// --- [VALUES] --------------------------------------------------------------------------

const FILE: &str = "zirbana/Zirbana.g.cs";
const LIBRARY: &str = "Zirbana";

// --- [TYPES] ---------------------------------------------------------------------------

#[derive(Deserialize)]
#[serde(rename_all = "PascalCase")]
struct Evaluation {
    properties: Properties,
    items: Items,
}

#[derive(Deserialize)]
#[serde(rename_all = "PascalCase")]
struct Properties {
    root_namespace: String,
    target_framework: String,
    target_frameworks: String,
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
    fn library(&self) -> Library {
        let packaged = self.packages.iter().any(|package| package.identity.eq_ignore_ascii_case(LIBRARY));
        let built = self.projects.iter().any(|project| project.filename.eq_ignore_ascii_case(LIBRARY));
        if packaged || built { Library::Referenced } else { Library::Embedded }
    }
}

#[derive(Deserialize)]
#[serde(rename_all = "PascalCase")]
struct Reference {
    identity: String,
    filename: String,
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

// --- [OPERATIONS] ----------------------------------------------------------------------

pub(super) async fn locate(project: &Path, toolchain: Toolchain<'_>, slots: &Semaphore) -> Result<Option<GeneratedFile>, ProjectError> {
    let Some(stem) = project.file_stem().and_then(|stem| stem.to_str()).filter(|_| project.extension().is_some_and(|ext| ext.eq_ignore_ascii_case("csproj"))) else { return Ok(None) };
    match fs_err::tokio::metadata(project).await {
        Ok(found) if found.is_file() => (),
        Err(source) if !matches!(source.kind(), ErrorKind::NotFound | ErrorKind::NotADirectory) => return Err(unread(project)(source)),
        _ => return Ok(None),
    }
    let folder = project.parent().filter(|path| !path.as_os_str().is_empty()).unwrap_or_else(|| Path::new("."));
    let path = folder.join(FILE);
    let actual = match fs_err::tokio::canonicalize(&path).await {
        Ok(actual) => Some(actual),
        Err(absent) if absent.kind() == ErrorKind::NotFound => None,
        Err(source) => return Err(unread(&path)(source)),
    };

    let evaluate = async |framework: Option<&str>| {
        let _permit = slots.acquire().await.map_err(|error| unread(project)(std::io::Error::other(error)))?;
        evaluate(folder, project, framework, toolchain).await
    };
    let evaluated = evaluate(None).await?;
    let frameworks = evaluated.properties.target_frameworks.split(';').map(str::trim).filter(|name| !name.is_empty() && evaluated.properties.target_framework.trim().is_empty());
    let evaluations = join_all(frameworks.unique().map(|name| evaluate(Some(name)))).await;
    let mut targets = Vec::new();
    for evaluation in evaluations.is_empty().then_some(Ok(evaluated)).into_iter().chain(evaluations) {
        let evaluation = evaluation?;
        compiles(&evaluation, folder, &path, actual.as_deref())
            .await
            .then_some(())
            .ok_or_else(|| refused(project, format_args!("excludes `{}` from C# compilation for {}", path.display(), evaluation.properties.target_framework)))?;
        let root = evaluation.properties.root_namespace.trim();
        targets.push((csharp::namespace(if root.is_empty() { stem } else { root }), evaluation.items.library()));
    }
    let library = if targets.iter().all(|(_, library)| *library == Library::Referenced) { Library::Referenced } else { Library::Embedded };
    match targets.iter().map(|(namespace, _)| namespace).all_equal_value() {
        Ok(namespace) => Ok(Some(GeneratedFile { path, target: Target::CSharp { namespace: namespace.clone(), library } })),
        Err(_) => Err(refused(project, format_args!("produces different root namespaces: {}", targets.iter().map(|(namespace, _)| namespace).format(", ")))),
    }
}

async fn evaluate(folder: &Path, project: &Path, framework: Option<&str>, toolchain: Toolchain<'_>) -> Result<Evaluation, ProjectError> {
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
            "-getProperty:RootNamespace,TargetFramework,TargetFrameworks",
            "-p:MSBuildProvideItemGlobs=Compile",
            "-getItem:Compile,MSBuildItemGlob,PackageReference,ProjectReference",
        ])
        .args(framework.map(|framework| format!("-p:TargetFramework={framework}")));
    decode(&run(command, project, "MSBuild", toolchain, &[]).await?, project, "MSBuild")
}

async fn compiles(Evaluation { items, .. }: &Evaluation, folder: &Path, path: &Path, actual: Option<&Path>) -> bool {
    let matches = |list: &str| {
        list.split(';').map(str::trim).filter(|pattern| !pattern.is_empty()).any(|pattern| {
            let spec = PathBuf::from(escape_pattern(&pattern.replace('\\', "/")));
            let glob = spec.normalize_lexically().ok().or_else(|| Path::new(&globset::escape(folder.to_str()?)).join(&spec).normalize_lexically().ok());
            let matcher = glob.as_deref().and_then(Path::to_str).and_then(|glob| GlobBuilder::new(glob).literal_separator(true).case_insensitive(true).build().ok()).map(|glob| glob.compile_matcher());
            let absolute = glob.as_deref().is_some_and(Path::is_absolute);
            let candidates = if absolute { [Some(path), actual] } else { [Some(Path::new(FILE)), None] };
            matcher.is_some_and(|matcher| candidates.into_iter().flatten().any(|candidate| matcher.is_match(candidate)))
        })
    };
    let globbed = items.globs.iter().any(|glob| matches(&glob.include) && !matches(&glob.exclude) && !matches(&glob.remove));
    if actual.is_none() && globbed || items.compile.iter().any(|item| item.full_path.normalize_lexically().is_ok_and(|item| item == path)) {
        return true;
    }
    for item in items.compile.iter().filter(|_| actual.is_some()) {
        if fs_err::tokio::canonicalize(&item.full_path).await.ok().as_deref() == actual {
            return true;
        }
    }
    false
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
