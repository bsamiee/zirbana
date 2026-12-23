use core::assert_matches;
use std::path::{Path, PathBuf};
use std::process::Command;

use rstest::rstest;
use serde_json::{Value, json};
use tempfile::TempDir;
use zirbana::app::App;
use zirbana::app::source::Source;
use zirbana_configuration::errors::ToolFailure;
use zirbana_configuration::{ProjectError, SourceTree, Toolchain};

use super::{DOTNET_FRAMEWORK, Failure, PORTFOLIO, ROOT, dotnet, stated, write_csproj};

const FOLDER: &str = "apps/portfolio";
const PROJECT: &str = "apps/portfolio/tsconfig.json";
const API: &str = "apps/api";

fn project_tree(files: &[(&str, &str)]) -> Result<(TempDir, PathBuf), Failure> {
    let temp = TempDir::new()?;
    let root = fs_err::canonicalize(temp.path())?;
    files.iter().try_for_each(|(path, text)| {
        let file = root.join(path);
        fs_err::create_dir_all(file.with_file_name(""))?;
        fs_err::write(file, text)
    })?;
    Ok((temp, root))
}

fn source_tree(root: &Path) -> SourceTree<'_> { SourceTree::new(root).with_toolchain(Toolchain { compiler_root: Some(Path::new(ROOT)), ..Toolchain::default() }) }

async fn rendered(root: &Path, app: &App) -> Result<(PathBuf, String), Failure> {
    let file = source_tree(root).locate(&app.source).await?.ok_or_else(|| Failure::Unplaced { project: root.to_owned() })?;
    let source = file.render(app);
    Ok((file.path, source))
}

async fn generated(root: &Path, source: Value) -> Result<(PathBuf, String), Failure> {
    let app = App { source: serde_path_to_error::deserialize(source)?, ..stated(PORTFOLIO, "portfolio")? };
    rendered(root, &app).await
}

#[rstest]
#[case::no_config(&[("apps/portfolio/tsconfig.tsbuildinfo", "stale compiler state")], "", None)]
#[case::inherited_config_dir(
    &[(PROJECT, r#"{ "extends": "../../tsconfig.base.json" }"#), ("tsconfig.base.json", r#"{ "compilerOptions": { "rootDir": "${configDir}/src" } }"#)],
    "src", Some("tsconfig.json")
)]
#[case::deepest_compiling_project(
    &[(PROJECT, "{}"), ("apps/portfolio/tsconfig.build.json", r#"{ "compilerOptions": { "rootDir": "src", }, }"#)],
    "src", Some("tsconfig.build.json")
)]
#[case::referenced_leaf_project(
    &[
        (PROJECT, r#"{ "files": [], "references": [{ "path": "./worker" }] }"#),
        ("apps/portfolio/worker/tsconfig.json", r#"{ "compilerOptions": { "rootDir": "src", "composite": true }, "include": ["src"] }"#),
    ],
    "worker/src", Some("worker/tsconfig.json")
)]
#[case::app_project_excludes_tooling(
    &[
        ("apps/portfolio/tsconfig.app.json", r#"{ "compilerOptions": { "rootDir": "src" }, "include": ["src"] }"#),
        ("apps/portfolio/tsconfig.node.json", r#"{ "compilerOptions": { "rootDir": "config/deep" }, "include": ["config/deep/*.ts"] }"#),
        ("apps/portfolio/config/deep/setup.ts", "export const setup = true;"),
    ],
    "src", Some("tsconfig.app.json")
)]
#[case::explicit_file_imports_generated_module(
    &[
        ("apps/portfolio/tsconfig.worker.json", r#"{ "compilerOptions": { "rootDir": "worker", "allowImportingTsExtensions": true }, "files": ["worker/main.ts"], "exclude": ["worker/zirbana"] }"#),
        ("apps/portfolio/worker/main.ts", "import { fixtures } from './zirbana/resources.ts'; export const job: 'queue' = fixtures.jobs.request;"),
    ],
    "worker", Some("tsconfig.worker.json")
)]
#[case::extends_package_config(
    &[(PROJECT, r#"{ "extends": "@acme/tsconfig" }"#), ("node_modules/@acme/tsconfig/tsconfig.json", r#"{ "compilerOptions": { "rootDir": "${configDir}/lib" } }"#)],
    "lib", Some("tsconfig.json")
)]
#[tokio::test]
async fn typescript_selects_a_root_that_compiles_the_app_file(#[case] files: &[(&str, &str)], #[case] source_root: &str, #[case] project_file: Option<&str>) -> Result<(), Failure> {
    let (_temp, root) = project_tree(files)?;
    let folder = root.join(FOLDER);
    let (path, source) = rendered(&root, &stated(PORTFOLIO, "portfolio")?).await?;
    let expected = Path::new(FOLDER).join(source_root).join("zirbana/resources.ts");
    assert_eq!(path, expected, "project files {files:?}");
    let path = root.join(path);
    project_file.map_or(Ok(()), |config| {
        fs_err::create_dir_all(path.with_file_name(""))?;
        fs_err::write(&path, &source)?;
        let compiler = Path::new(ROOT).join("node_modules/.bin/tsc");
        let output = Command::new(&compiler).current_dir(&folder).args(["--noEmit", "--target", "esnext", "--module", "nodenext", "--listFiles", "--pretty", "false", "-p", config]).output()?;
        let printed = String::from_utf8(output.stdout)?;
        assert_eq!(output.status.code(), Some(0), "{config}: {printed}{}", String::from_utf8_lossy(&output.stderr));
        assert!(printed.lines().any(|file| Path::new(file) == path), "{config} omitted {} from its source files", path.display());
        Ok(())
    })
}

#[rstest]
#[case::missing_comma(&[(PROJECT, r#"{ "compilerOptions": { "rootDir": "src" "strict": true } }"#)], "',' expected")]
#[case::root_requires_a_string(&[(PROJECT, r#"{ "compilerOptions": { "rootDir": 3 } }"#)], "TS5024")]
#[case::missing_base(&[(PROJECT, r#"{ "extends": "./absent" }"#)], "./absent")]
#[case::circular_base(&[(PROJECT, r#"{ "extends": "./a.json" }"#), ("apps/portfolio/a.json", r#"{ "extends": "./tsconfig.json" }"#)], "Circular")]
#[tokio::test]
async fn typescript_preserves_the_compiler_diagnostic_and_config(#[case] files: &[(&str, &str)], #[case] message: &str) -> Result<(), Failure> {
    let (_temp, root) = project_tree(files)?;
    let config = root.join(PROJECT);
    assert_matches!(
        source_tree(&root).locate(&stated(PORTFOLIO, "portfolio")?.source).await,
        Err(ProjectError::Tool { tool: "TypeScript", project, cause: ToolFailure::Diagnostic(diagnostic) })
            if project == config && diagnostic.contains(message),
        "compiler should attribute {message:?} to {}", config.display()
    );
    Ok(())
}

#[rstest]
#[case::root_outside_project_tree(&[(PROJECT, r#"{ "compilerOptions": { "rootDir": "../../outside" } }"#)], "outside")]
#[case::inherited_root_relative_to_base(
    &[(PROJECT, r#"{ "extends": "../../tsconfig.base.json" }"#), ("tsconfig.base.json", r#"{ "compilerOptions": { "rootDir": "src" } }"#)],
    "src"
)]
#[tokio::test]
async fn typescript_refuses_a_root_that_excludes_the_selected_app_file(#[case] files: &[(&str, &str)], #[case] stated_root: &str) -> Result<(), Failure> {
    let (_temp, root) = project_tree(files)?;
    let expected_config = root.join(PROJECT);
    let expected_root = root.join(stated_root);
    let expected_target = root.join(FOLDER).join("zirbana/resources.ts");
    assert_matches!(
        source_tree(&root).locate(&stated(PORTFOLIO, "portfolio")?.source).await,
        Err(ProjectError::TypeScriptExcluded { config, root, target })
            if config == expected_config && root == expected_root && target == expected_target,
        "{} cannot emit {}", expected_config.display(), expected_target.display()
    );
    Ok(())
}

#[rstest]
#[case::uv_normalizes_distribution_name("[project]\nname = \"My.App--Name\"", &["src/my_app_name"], "src", "my_app_name")]
#[case::uv_explicit_namespace(
    "[project]\nname = \"api\"\n\n[tool.uv.build-backend]\nmodule-root = \"lib\"\nmodule-name = \"company.service\"",
    &["src/api", "lib/company/service"], "lib", "company.service"
)]
#[case::hatchling_prefers_flat_package(
    "[build-system]\nbuild-backend = \"hatchling.build\"\n\n[project]\nname = \"my-api\"",
    &["my_api", "src/my_api"], "", "my_api"
)]
#[case::hatchling_before_package_creation("[build-system]\nbuild-backend = \"hatchling.build\"\n\n[project]\nname = \"my-api\"", &[], "src", "my_api")]
#[case::hatchling_wheel_target_overrides_build_defaults(
    concat!(
        "[build-system]\nbuild-backend = \"hatchling.build\"\n\n[project]\nname = \"api\"\n\n",
        "[tool.hatch.build]\npackages = [\"lib/core\"]\n\n[tool.hatch.build.targets.wheel]\npackages = [\"src/service\"]",
    ),
    &["src/api", "lib/core", "src/service"], "src", "service"
)]
#[case::maturin_native_submodule(
    "[build-system]\nbuild-backend = \"maturin\"\n\n[project]\nname = \"my-api\"\n\n[tool.maturin]\npython-source = \"python\"\nmodule-name = \"geo._native\"",
    &["python/geo", "src/my_api"], "python", "geo"
)]
#[case::published_import_takes_precedence_over_private_helper(
    "[project]\nname = \"desk\"\nimport-names = [\"support; private\", \"billing\"]",
    &["src/support", "billing", "src/desk"], "", "billing"
)]
#[tokio::test]
async fn python_places_resources_inside_the_backend_package(#[case] pyproject: &str, #[case] packages: &[&str], #[case] import_root: &str, #[case] package: &str) -> Result<(), Failure> {
    let (_temp, root) = project_tree(&[("apps/api/pyproject.toml", pyproject)])?;
    let folder = root.join(API);
    packages.iter().try_for_each(|name| {
        let dir = folder.join(name);
        fs_err::create_dir_all(&dir)?;
        fs_err::write(dir.join("__init__.py"), "")
    })?;
    let (path, source) = generated(&root, json!({"python": {"folder": API}})).await?;
    let imports = Path::new(API).join(import_root);
    let expected = imports.join(package.replace('.', "/")).join("zirbana/__init__.py");
    assert_eq!(path, expected, "{pyproject}");
    let path = root.join(path);
    fs_err::create_dir_all(path.with_file_name(""))?;
    fs_err::write(path, source)?;
    let read = Command::new("python3")
        .args(["-I", "-B", "-c"])
        .arg(format!("import sys; sys.path.insert(0, sys.argv[1]); from {package}.zirbana import fixtures; print(fixtures.jobs.request)"))
        .arg(root.join(imports))
        .output()?;
    assert_eq!((read.status.code(), read.stdout.as_slice()), (Some(0), b"\"queue\"\n".as_slice()), "{pyproject}: {}", String::from_utf8_lossy(&read.stderr));
    Ok(())
}

#[rstest]
#[case::missing_project("[build-system]\nbuild-backend = \"hatchling.build\"", |error: &ProjectError, config: &Path| matches!(error, ProjectError::PythonProjectName { config: path } if path == config))]
#[case::unknown_backend("[project]\nname = \"api\"\n[build-system]\nbuild-backend = \"build.unknown\"", |error: &ProjectError, config: &Path| matches!(error, ProjectError::PythonBackend { config: path, backend } if path == config && backend == "build.unknown"))]
#[case::wrong_module_type("[project]\nname = \"api\"\n[tool.uv.build-backend]\nmodule-root = 3", |error: &ProjectError, config: &Path| matches!(error, ProjectError::Pyproject { config: path, source } if path == config && source.to_string().contains("expected a string")))]
#[case::owned_and_shared_import("[project]\nname = \"api\"\nimport-names = [\"company\", \"api\"]\nimport-namespaces = [\"company\", \"api\"]",
    |error: &ProjectError, config: &Path| matches!(error, ProjectError::PythonImportOverlap { config: path, imports } if path == config && imports == &["api", "company"]))]
#[tokio::test]
async fn python_project_refusals_name_the_file_and_wrong_value(#[case] pyproject: &str, #[case] cause: fn(&ProjectError, &Path) -> bool) -> Result<(), Failure> {
    let (_temp, root) = project_tree(&[("apps/api/pyproject.toml", pyproject)])?;
    let config = root.join(API).join("pyproject.toml");
    let source: Source = serde_path_to_error::deserialize(json!({"python": {"folder": API}}))?;
    assert_matches!(
        source_tree(&root).locate(&source).await,
        Err(error) if cause(&error, &config),
        "{pyproject}"
    );
    Ok(())
}

#[rstest]
#[case::pep_794("[project]\nname = \"desk\"\nimport-names = [\"desk.worker\", \"admin\", \"desk\"]")]
#[case::uv_module_array("[project]\nname = \"desk\"\n[tool.uv.build-backend]\nmodule-name = [\"desk.worker\", \"desk\", \"admin\"]")]
#[tokio::test]
async fn python_project_reports_each_declared_import_when_there_is_no_single_owner(#[case] pyproject: &str) -> Result<(), Failure> {
    let (_temp, root) = project_tree(&[("apps/api/pyproject.toml", pyproject)])?;
    let config = root.join(API).join("pyproject.toml");
    let source: Source = serde_path_to_error::deserialize(json!({"python": {"folder": API}}))?;
    assert_matches!(
        source_tree(&root).locate(&source).await,
        Err(ProjectError::PythonPackages { config: refused, packages })
            if refused == config && packages == ["admin", "desk"],
        "{pyproject}"
    );
    Ok(())
}

#[rstest]
#[case::hyphen("my-api.csproj", "", "my_api", "my_api.Resources")]
#[case::leading_digit("3d.Api.csproj", "", "_3d.Api", "_3d.Api.Resources")]
#[case::evaluated_reserved_segment("Api.csproj", "<PropertyGroup><RootNamespace>Studio.event</RootNamespace></PropertyGroup>", "Studio.@event", "Studio.event.Resources")]
#[tokio::test]
async fn csharp_namespaces_allow_an_app_to_reference_the_binding(#[case] filename: &str, #[case] configuration: &str, #[case] qualified: &str, #[case] runtime: &str) -> Result<(), Failure> {
    let temp = TempDir::new()?;
    let root = fs_err::canonicalize(temp.path())?;
    let project = root.join(filename);
    write_csproj(&project, "Exe", configuration)?;
    let (path, source) = generated(&root, json!({"dotnet": {"project": filename}})).await?;
    assert_eq!(path, Path::new("zirbana/Zirbana.g.cs"), "{filename}");
    let path = root.join(path);
    fs_err::create_dir_all(path.with_file_name(""))?;
    fs_err::write(path, source)?;
    fs_err::write(root.join("Program.cs"), format!("System.Console.Write(typeof({qualified}.Resources).FullName);"))?;
    let output = Command::new("dotnet").arg(dotnet(&project)?).output()?;
    assert_eq!((output.status.code(), output.stdout.as_slice()), (Some(0), runtime.as_bytes()), "{filename}: {}", String::from_utf8_lossy(&output.stderr));
    Ok(())
}

#[rstest]
#[case::default_items_disabled("<PropertyGroup><EnableDefaultCompileItems>false</EnableDefaultCompileItems></PropertyGroup>")]
#[case::generated_file_removed(r#"<ItemGroup><Compile Remove="zirbana/Zirbana.g.cs" /></ItemGroup>"#)]
#[tokio::test]
async fn csharp_refuses_to_place_a_binding_when_msbuild_excludes_it(#[case] configuration: &str) -> Result<(), Failure> {
    let temp = TempDir::new()?;
    let root = fs_err::canonicalize(temp.path())?;
    let project = root.join("Api.csproj");
    let target = root.join("zirbana/Zirbana.g.cs");
    write_csproj(&project, "Library", configuration)?;
    let source: Source = serde_path_to_error::deserialize(json!({"dotnet": {"project": "Api.csproj"}}))?;
    assert_matches!(
        source_tree(&root).locate(&source).await,
        Err(ProjectError::DotnetExcluded { project: refused, target: excluded, framework })
            if refused == project && excluded == target && framework.as_deref() == Some(DOTNET_FRAMEWORK),
        "{} excludes {} with {configuration}", project.display(), target.display(),
    );
    assert!(!fs_err::exists(&target)?, "placement must leave the excluded output absent");
    Ok(())
}
