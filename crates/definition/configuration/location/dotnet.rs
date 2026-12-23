use std::io::ErrorKind;
use std::path::{Path, PathBuf};
use std::process::Command;

use globset::GlobBuilder;
use itertools::Itertools;
use serde::Deserialize;

use super::{CSharpNamespace, GeneratedFile, Target, Toolchain, decode, on, run, tool};
use crate::errors::{ProjectError, ToolFailure};

// --- [TYPES] ---------------------------------------------------------------------------

#[derive(Deserialize)]
#[serde(rename_all = "PascalCase")]
struct Evaluation {
    properties: Properties,
    items: Items,
}

#[derive(Default, Deserialize)]
#[serde(default, rename_all = "PascalCase")]
struct Properties {
    root_namespace: String,
    target_framework: String,
    target_frameworks: String,
    enable_default_items: String,
    enable_default_compile_items: String,
    default_item_excludes: String,
    default_item_excludes_in_project_folder: String,
    default_excludes_in_project_folder: String,
}

#[derive(Deserialize)]
#[serde(rename_all = "PascalCase")]
struct Items {
    #[serde(default)]
    compile: Vec<CompileItem>,
    #[serde(default, rename = "MSBuildItemGlob")]
    globs: Vec<CompileGlob>,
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

pub(super) async fn locate(project: &Path, toolchain: Toolchain<'_>) -> Result<Option<GeneratedFile>, ProjectError> {
    let Some(stem) = project.file_stem().and_then(|stem| stem.to_str()).filter(|_| project.extension().is_some_and(|ext| ext.eq_ignore_ascii_case("csproj"))) else { return Ok(None) };
    let folder = project.parent().filter(|path| !path.as_os_str().is_empty()).unwrap_or_else(|| Path::new("."));
    let metadata = match fs_err::tokio::metadata(project).await {
        Err(absent) if matches!(absent.kind(), ErrorKind::NotFound | ErrorKind::NotADirectory) => return Ok(None),
        observed => observed.map_err(on(project))?,
    };
    let Some(()) = metadata.is_file().then_some(()) else { return Ok(None) };
    let relative = Path::new("zirbana/Zirbana.g.cs");
    let path = folder.join(relative);
    let actual = match fs_err::tokio::canonicalize(&path).await {
        Ok(actual) => Some(actual),
        Err(absent) if absent.kind() == ErrorKind::NotFound => None,
        Err(source) => return Err(on(&path)(source)),
    };

    let evaluated = evaluate(folder, project, None, toolchain).await?;
    let mut targets = evaluated.properties.target_frameworks.split(';').map(str::trim).filter(|name| !name.is_empty()).unique().peekable();
    let mut names = Vec::new();
    match (evaluated.properties.target_framework.trim().is_empty(), targets.peek()) {
        (true, Some(_)) =>
            for framework in targets {
                let inner = evaluate(folder, project, Some(framework), toolchain).await?;
                names.push(inspect(inner, folder, project, &path, relative, actual.as_deref()).await?);
            },
        _ => names.push(inspect(evaluated, folder, project, &path, relative, actual.as_deref()).await?),
    }
    let namespaces = names
        .iter()
        .map(|name| {
            let trimmed = name.trim();
            CSharpNamespace::from_root(if trimmed.is_empty() { stem } else { trimmed })
        })
        .collect::<Vec<_>>();
    let namespace = match namespaces.split_first() {
        Some((first, other)) if other.iter().all(|namespace| namespace == first) => first.clone(),
        _ => return Err(ProjectError::Namespaces { project: project.into(), namespaces: names }),
    };
    Ok(Some(GeneratedFile { path, target: Target::CSharp { namespace } }))
}

async fn evaluate(folder: &Path, project: &Path, framework: Option<&str>, toolchain: Toolchain<'_>) -> Result<Evaluation, ProjectError> {
    const PROPERTIES: &str = concat!(
        "-getProperty:RootNamespace,TargetFramework,TargetFrameworks,",
        "EnableDefaultItems,EnableDefaultCompileItems,DefaultItemExcludes,DefaultItemExcludesInProjectFolder,DefaultExcludesInProjectFolder",
    );
    let mut command = Command::new("dotnet");
    command
        .current_dir(folder)
        .args(["msbuild"])
        .arg(project)
        .env("DOTNET_NOLOGO", "1")
        .args(["-nologo", "-nodeReuse:false", "-verbosity:quiet", PROPERTIES, "-p:MSBuildProvideItemGlobs=Compile", "-getItem:Compile,MSBuildItemGlob"])
        .args(framework.map(|framework| format!("-p:TargetFramework={framework}")));
    let output = run(command, project, "MSBuild", toolchain, None).await?;
    decode(&output.stdout).map_err(|source| tool(project, "MSBuild")(ToolFailure::Output(source)))
}

async fn inspect(Evaluation { properties, items }: Evaluation, folder: &Path, project: &Path, path: &Path, relative: &Path, actual: Option<&Path>) -> Result<String, ProjectError> {
    let disabled = [&properties.enable_default_items, &properties.enable_default_compile_items].iter().any(|value| value.trim().eq_ignore_ascii_case("false"));
    let matches = |list: &str| {
        list.split(';').map(str::trim).filter(|pattern| !pattern.is_empty()).any(|pattern| {
            let spec = PathBuf::from(escape_pattern(&pattern.replace('\\', "/")));
            let Some(glob) = spec.normalize_lexically().ok().or_else(|| Path::new(&globset::escape(folder.to_str()?)).join(&spec).normalize_lexically().ok()) else { return false };
            let Some(source) = glob.to_str() else { return false };
            GlobBuilder::new(source).literal_separator(true).case_insensitive(true).build().is_ok_and(|compiled| {
                let matcher = compiled.compile_matcher();
                if glob.is_absolute() { matcher.is_match(path) || actual.is_some_and(|actual| matcher.is_match(actual)) } else { matcher.is_match(relative) }
            })
        })
    };
    let omitted = match items.globs.as_slice() {
        [] =>
            disabled || [&properties.default_item_excludes, &properties.default_item_excludes_in_project_folder, &properties.default_excludes_in_project_folder].into_iter().any(|list| matches(list)),
        globs => !globs.iter().any(|glob| matches(&glob.include) && !matches(&glob.exclude) && !matches(&glob.remove)),
    };
    let direct = items.compile.iter().any(|item| item.full_path == path || item.full_path.normalize_lexically().is_ok_and(|normalized| normalized == path));
    let mut included = direct;
    if !direct && let Some(actual) = actual {
        for item in items.compile {
            if fs_err::tokio::canonicalize(&item.full_path).await.is_ok_and(|item| item == actual) {
                included = true;
                break;
            }
        }
    }
    if !included && (omitted || actual.is_some()) {
        let framework = properties.target_framework.trim();
        Err(ProjectError::DotnetExcluded { project: project.into(), target: path.into(), framework: (!framework.is_empty()).then(|| framework.to_owned()) })
    } else {
        Ok(properties.root_namespace)
    }
}

fn escape_pattern(pattern: &str) -> String {
    pattern
        .split_inclusive(['*', '?'])
        .map(|part| match part.strip_suffix('*').map(|literal| (literal, '*')).or_else(|| part.strip_suffix('?').map(|literal| (literal, '?'))) {
            Some((literal, wildcard)) => format!("{}{wildcard}", globset::escape(literal)),
            None => globset::escape(part),
        })
        .collect()
}

pub(super) fn namespace(stem: &str) -> Option<String> {
    let trimmed = stem.trim();
    if trimmed.is_empty() {
        return None;
    }
    let (leading, name) = trimmed.strip_prefix('.').map_or(("", trimmed), |name| ("_", name));
    let (name, trailing) = name.strip_suffix('.').map_or((name, ""), |name| (name, "_"));
    let name = format!("{leading}{name}{trailing}");
    let segments = name.split('.').map(|segment| {
        let safe = segment
            .trim_start_matches('@')
            .chars()
            .map(|character| match character {
                kept if kept == '_' || kept.is_alphanumeric() => kept,
                _ => '_',
            })
            .collect::<String>();
        match safe.chars().next() {
            None => "_".to_owned(),
            Some(first) if first.is_numeric() => format!("_{safe}"),
            Some(_) if keyword(&safe) => format!("@{safe}"),
            Some(_) => safe,
        }
    });
    Some(segments.collect::<Vec<_>>().join("."))
}

fn keyword(word: &str) -> bool {
    matches!(
        word,
        "abstract"
            | "as"
            | "base"
            | "bool"
            | "break"
            | "byte"
            | "case"
            | "catch"
            | "char"
            | "checked"
            | "class"
            | "const"
            | "continue"
            | "decimal"
            | "default"
            | "delegate"
            | "do"
            | "double"
            | "else"
            | "enum"
            | "event"
            | "explicit"
            | "extern"
            | "false"
            | "finally"
            | "fixed"
            | "float"
            | "for"
            | "foreach"
            | "goto"
            | "if"
            | "implicit"
            | "in"
            | "int"
            | "interface"
            | "internal"
            | "is"
            | "lock"
            | "long"
            | "namespace"
            | "new"
            | "null"
            | "object"
            | "operator"
            | "out"
            | "override"
            | "params"
            | "private"
            | "protected"
            | "public"
            | "readonly"
            | "ref"
            | "return"
            | "sbyte"
            | "sealed"
            | "short"
            | "sizeof"
            | "stackalloc"
            | "static"
            | "string"
            | "struct"
            | "switch"
            | "this"
            | "throw"
            | "true"
            | "try"
            | "typeof"
            | "uint"
            | "ulong"
            | "unchecked"
            | "unsafe"
            | "ushort"
            | "using"
            | "virtual"
            | "void"
            | "volatile"
            | "while"
    )
}
