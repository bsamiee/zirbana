use core::assert_matches;
use std::path::{Path, PathBuf};
use std::process::Command;

use futures::future::join_all;
use rstest::rstest;
use serde_json::{Value, json};
use tempfile::TempDir;
use zirbana::app::App;
use zirbana::app::source::Source;
use zirbana_configuration::{Library, ProjectError, SourceTree, Target, Toolchain};

use super::{DOTNET_FRAMEWORK, Failure, ROOT, dotnet, passed, write_csproj};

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

fn source_tree(root: &Path) -> SourceTree<'_> { SourceTree { root, toolchain: Toolchain { compiler_root: Some(Path::new(ROOT)), .. }, .. } }

async fn rendered(root: &Path, app: &App) -> Result<(PathBuf, String), Failure> {
    let file = source_tree(root).locate(&app.source).await?.ok_or_else(|| Failure::Unplaced { project: root.to_owned() })?;
    let source = file.render(app);
    Ok((file.path, source))
}

fn app(source: &Value) -> Result<App, Failure> {
    Ok(serde_path_to_error::deserialize(json!({ "id": "app:portfolio", "source": source, "resources": { "db": { "postgres": { "extensions": ["vector"] } } } }))?)
}

fn node() -> Result<App, Failure> { app(&json!({ "node": { "path": FOLDER } })) }

async fn generated(root: &Path, source: Value) -> Result<(PathBuf, String), Failure> { rendered(root, &app(&source)?).await }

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
        ("apps/portfolio/worker/main.ts", "import { fixtures } from './zirbana/resources.ts'; export const db = fixtures.db.request.postgres;"),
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
    let (path, source) = rendered(&root, &node()?).await?;
    let expected = Path::new(FOLDER).join(source_root).join("zirbana/resources.ts");
    assert_eq!(path, expected, "project files {files:?}");
    let path = root.join(path);
    project_file.map_or(Ok(()), |config| {
        fs_err::create_dir_all(path.with_file_name(""))?;
        fs_err::write(&path, &source)?;
        let mut compiler = Command::new(Path::new(ROOT).join("node_modules/.bin/tsc"));
        let printed = passed(compiler.current_dir(&folder).args(["--noEmit", "--target", "esnext", "--module", "nodenext", "--listFiles", "--pretty", "false", "-p", config]))?;
        assert!(printed.lines().any(|file| Path::new(file) == path), "{config} omitted {} from its source files", path.display());
        Ok(())
    })
}

#[rstest]
#[case::missing_comma(&[(PROJECT, r#"{ "compilerOptions": { "rootDir": "src" "strict": true } }"#)], "',' expected")]
#[case::circular_base(&[(PROJECT, r#"{ "extends": "./a.json" }"#), ("apps/portfolio/a.json", r#"{ "extends": "./tsconfig.json" }"#)], "Circular")]
#[tokio::test]
async fn typescript_preserves_the_compiler_diagnostic_and_config(#[case] files: &[(&str, &str)], #[case] message: &str) -> Result<(), Failure> {
    let (_temp, root) = project_tree(files)?;
    let config = root.join(PROJECT);
    assert_matches!(
        source_tree(&root).locate(&node()?.source).await,
        Err(ProjectError::Refused { project, reason }) if project == config && reason.contains(message),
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
        source_tree(&root).locate(&node()?.source).await,
        Err(ProjectError::Refused { project, reason })
            if project == expected_config && [&expected_root, &expected_target].iter().all(|path| reason.contains(&path.display().to_string())),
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
    let (path, source) = generated(&root, json!({"python": {"path": API}})).await?;
    let imports = Path::new(API).join(import_root);
    let expected = imports.join(package.replace('.', "/")).join("app_resources/__init__.py");
    assert_eq!(path, expected, "{pyproject}");
    let path = root.join(path);
    fs_err::create_dir_all(path.with_file_name(""))?;
    fs_err::write(path, source)?;
    let read = format!("import json, sys; sys.path.insert(0, sys.argv[1]); from {package}.app_resources import fixtures; print(json.loads(fixtures.db.request)['postgres']['extensions'][0])");
    assert_eq!(passed(Command::new("python3").args(["-I", "-B", "-c", &read]).arg(root.join(imports)))?, "vector\n", "{pyproject}");
    Ok(())
}

#[rstest]
#[case::missing_project("[build-system]\nbuild-backend = \"hatchling.build\"", &["neither a project name"])]
#[case::unknown_backend("[project]\nname = \"api\"\n[build-system]\nbuild-backend = \"build.unknown\"", &["`build.unknown`"])]
#[case::wrong_module_type("[project]\nname = \"api\"\n[tool.uv.build-backend]\nmodule-root = 3", &["`tool.uv.build-backend.module-root`", "string"])]
#[case::owned_and_shared_import("[project]\nname = \"api\"\nimport-names = [\"company\", \"api\"]\nimport-namespaces = [\"company\", \"api\"]", &["api, company"])]
#[case::pep_794("[project]\nname = \"desk\"\nimport-names = [\"desk.worker\", \"admin\", \"desk\"]", &["admin, desk"])]
#[case::uv_module_array("[project]\nname = \"desk\"\n[tool.uv.build-backend]\nmodule-name = [\"desk.worker\", \"desk\", \"admin\"]", &["admin, desk"])]
#[tokio::test]
async fn python_project_refusals_name_the_file_and_wrong_value(#[case] pyproject: &str, #[case] words: &[&str]) -> Result<(), Failure> {
    let (_temp, root) = project_tree(&[("apps/api/pyproject.toml", pyproject)])?;
    let config = root.join(API).join("pyproject.toml");
    let source: Source = serde_path_to_error::deserialize(json!({"python": {"path": API}}))?;
    assert_matches!(
        source_tree(&root).locate(&source).await,
        Err(ProjectError::Refused { project, reason }) if project == config && words.iter().all(|word| reason.contains(word)),
        "{pyproject}"
    );
    Ok(())
}

#[tokio::test]
async fn csharp_namespaces_allow_an_app_to_reference_the_binding() -> Result<(), Failure> {
    let cases = [
        ("my-api.csproj", "", "my_api", "my_api.Resources"),
        ("3d.Api.csproj", "", "_3d.Api", "_3d.Api.Resources"),
        ("Api.csproj", "<PropertyGroup><RootNamespace>Studio.event</RootNamespace></PropertyGroup>", "Studio.@event", "Studio.event.Resources"),
    ];
    let (paths, bindings) = join_all(cases.map(async |(filename, configuration, ..)| {
        let (_temp, root) = project_tree(&[])?;
        write_csproj(&root.join(filename), "Exe", configuration)?;
        generated(&root, json!({"dotnet": {"path": filename}})).await
    }))
    .await
    .into_iter()
    .collect::<Result<(Vec<_>, Vec<_>), _>>()?;
    assert_eq!(paths, cases.map(|_| Path::new("zirbana/Zirbana.g.cs")));
    let main = cases.map(|(_, _, qualified, _)| format!("System.Console.WriteLine(typeof({qualified}.Resources).FullName);")).join("\n");
    let (_temp, root) = project_tree(&[("Program.cs", &main)])?;
    core::iter::zip(cases, bindings).try_for_each(|((filename, ..), binding)| fs_err::write(root.join(filename).with_extension("cs"), binding))?;
    let project = root.join("Namespaces.csproj");
    write_csproj(&project, "Exe", "")?;
    let names = passed(&mut dotnet(&project)?)?;
    assert_eq!(names.lines().collect::<Vec<_>>(), cases.map(|(_, _, _, runtime)| runtime), "{cases:?}");
    Ok(())
}

#[rstest]
#[case::none("", Library::Embedded)]
#[case::connections(r#"<ItemGroup><PackageReference Include="Zirbana" Version="1.0.0" /></ItemGroup>"#, Library::Referenced)]
#[case::engine_which_brings_the_connections(r#"<ItemGroup><ProjectReference Include="../Zirbana.Engine/Zirbana.Engine.csproj" /></ItemGroup>"#, Library::Referenced)]
#[tokio::test]
async fn csharp_shares_the_connection_types_an_app_already_references(#[case] references: &str, #[case] shared: Library) -> Result<(), Failure> {
    let (_temp, root) = project_tree(&[])?;
    write_csproj(&root.join("Api.csproj"), "Library", references)?;
    let source: Source = serde_path_to_error::deserialize(json!({"dotnet": {"path": "Api.csproj"}}))?;
    let located = source_tree(&root).locate(&source).await?.map(|file| file.target);
    assert_eq!(located, Some(Target::CSharp { namespace: "@Api".to_owned(), library: shared }), "{references}");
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
    let source: Source = serde_path_to_error::deserialize(json!({"dotnet": {"path": "Api.csproj"}}))?;
    assert_matches!(
        source_tree(&root).locate(&source).await,
        Err(ProjectError::Refused { project: refused, reason })
            if refused == project && reason.contains(&target.display().to_string()) && reason.contains(DOTNET_FRAMEWORK),
        "{} excludes {} with {configuration}", project.display(), target.display(),
    );
    assert!(!fs_err::exists(&target)?, "placement must leave the excluded output absent");
    Ok(())
}
