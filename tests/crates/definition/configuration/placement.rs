use core::assert_matches;
use std::path::{Path, PathBuf};
use std::process::Command;

use futures::future::join_all;
use rstest::rstest;
use serde_json::{Value, json};
use tempfile::TempDir;
use zirbana::app::App;
use zirbana_configuration::{GeneratedFile, Library, ProjectError, SourceTree, Target, Toolchain};

use super::{Failure, ROOT, dotnet, passed, write_csproj};

// --- [FIXTURES] ------------------------------------------------------------------------

const FOLDER: &str = "apps/portfolio";
const PROJECT: &str = "apps/portfolio/tsconfig.json";
const PYPROJECT: &str = "apps/portfolio/pyproject.toml";
const CSPROJ: &str = "apps/portfolio/Api.csproj";
const MANIFEST: &str = "apps/portfolio/Cargo.toml";
const MAIN: (&str, &str) = ("apps/portfolio/src/main.rs", "");

macro_rules! csproj {
    ($more:literal) => {
        concat!(r#"<Project Sdk="Microsoft.NET.Sdk"><PropertyGroup><TargetFramework>net11.0</TargetFramework></PropertyGroup>"#, $more, "</Project>")
    };
}

macro_rules! frameworks {
    ($more:literal) => {
        concat!(r#"<Project Sdk="Microsoft.NET.Sdk"><PropertyGroup><TargetFrameworks>net10.0;net11.0</TargetFrameworks></PropertyGroup>"#, $more, "</Project>")
    };
}

macro_rules! cargo {
    ($more:literal) => {
        concat!("[workspace]\n\n[package]\nname = \"portfolio\"\nversion = \"0.1.0\"\nedition = \"2024\"\n\n", $more)
    };
}

fn project_tree(files: &[(&str, &str)]) -> Result<(TempDir, PathBuf), Failure> {
    let temp = TempDir::new()?;
    let root = fs_err::canonicalize(temp.path())?;
    fs_err::create_dir_all(root.join(FOLDER))?;
    files.iter().try_for_each(|(path, text)| {
        let file = root.join(path);
        fs_err::create_dir_all(file.with_file_name(""))?;
        fs_err::write(file, text)
    })?;
    Ok((temp, root))
}

fn source_tree(root: &Path) -> SourceTree<'_> { SourceTree { root, toolchain: Toolchain { compiler_root: Some(Path::new(ROOT)), .. }, .. } }

fn app(language: &str, path: &str) -> Result<App, Failure> {
    let source = Value::from_iter([(language, json!({ "path": path }))]);
    Ok(serde_path_to_error::deserialize(json!({ "id": "app:portfolio", "source": source, "resources": { "db": { "postgres": { "extensions": ["vector"] } } } }))?)
}

fn declared(project: &str) -> Result<App, Failure> {
    match project {
        PROJECT => app("node", FOLDER),
        PYPROJECT => app("python", FOLDER),
        MANIFEST => app("rust", FOLDER),
        path => app("dotnet", path),
    }
}

async fn located(tree: SourceTree<'_>, app: &App) -> Result<GeneratedFile, Failure> {
    let file = tree.locate([app]).await?.pop().map(|(_, file)| file).transpose()?;
    file.ok_or_else(|| Failure::Unplaced { project: tree.root.to_owned() })
}

// --- [TESTS] ---------------------------------------------------------------------------

// --- [LANGUAGES]

#[rstest]
#[case::no_config(&[("apps/portfolio/tsconfig.tsbuildinfo", "stale compiler state")], "zirbana/resources.ts", None)]
#[case::inherited_config_dir(
    &[(PROJECT, r#"{ "extends": "../../tsconfig.base.json" }"#), ("tsconfig.base.json", r#"{ "compilerOptions": { "rootDir": "${configDir}/src" } }"#)],
    "src/zirbana/resources.ts", Some("tsconfig.json")
)]
#[case::included_folder_before_it_exists(
    &[(PROJECT, r#"{ "extends": "../../tsconfig.base.json" }"#), ("tsconfig.base.json", r#"{ "include": ["${configDir}/src"] }"#)],
    "src/zirbana/resources.ts", Some("tsconfig.json")
)]
#[case::folder_a_stricter_build_shares(
    &[(PROJECT, "{}"), ("apps/portfolio/tsconfig.build.json", r#"{ "compilerOptions": { "rootDir": "src" }, "include": ["src"] }"#)],
    "src/zirbana/resources.ts", Some("tsconfig.build.json")
)]
#[case::variant_of_a_project_without_files(
    &[(PROJECT, r#"{ "files": [] }"#), ("apps/portfolio/tsconfig.app.json", r#"{ "include": ["src"] }"#)],
    "src/zirbana/resources.ts", Some("tsconfig.app.json")
)]
#[case::referenced_leaf_project(
    &[
        (PROJECT, r#"{ "files": [], "references": [{ "path": "./worker" }] }"#),
        ("apps/portfolio/worker/tsconfig.json", r#"{ "compilerOptions": { "rootDir": "src", "composite": true }, "include": ["src"] }"#),
    ],
    "worker/src/zirbana/resources.ts", Some("worker/tsconfig.json")
)]
#[case::app_project_excludes_tooling(
    &[
        ("apps/portfolio/tsconfig.app.json", r#"{ "compilerOptions": { "rootDir": "src" }, "include": ["src"] }"#),
        ("apps/portfolio/tsconfig.node.json", r#"{ "compilerOptions": { "rootDir": "config/deep" }, "include": ["config/deep/*.ts"] }"#),
        ("apps/portfolio/config/deep/setup.ts", "export const setup = true;"),
    ],
    "src/zirbana/resources.ts", Some("tsconfig.app.json")
)]
#[case::explicit_file_imports_generated_module(
    &[
        ("apps/portfolio/tsconfig.worker.json", r#"{ "compilerOptions": { "rootDir": "worker", "allowImportingTsExtensions": true }, "files": ["worker/main.ts"], "exclude": ["worker/zirbana"] }"#),
        ("apps/portfolio/worker/main.ts", "import { fixtures } from './zirbana/resources.ts'; export const db = fixtures.db.request.postgres;"),
    ],
    "worker/zirbana/resources.ts", Some("tsconfig.worker.json")
)]
#[case::first_of_the_included_folders(&[(PROJECT, r#"{ "include": ["src", "tests"] }"#)], "src/zirbana/resources.ts", Some("tsconfig.json"))]
#[case::app_before_the_package_it_references(
    &[
        (PROJECT, r#"{ "compilerOptions": { "rootDir": "src" }, "include": ["src"], "references": [{ "path": "../../packages/ui" }] }"#),
        ("packages/ui/tsconfig.json", r#"{ "compilerOptions": { "composite": true } }"#),
        ("packages/ui/button.ts", "export const button = true;"),
    ],
    "src/zirbana/resources.ts", None
)]
#[case::folder_a_workspace_project_includes(
    &[("tsconfig.json", r#"{ "include": ["apps/*/src"] }"#), ("apps/portfolio/src/main.ts", "export {};")],
    "src/zirbana/resources.ts", Some("../../tsconfig.json")
)]
#[case::workspace_project_that_leaves_the_app_out(
    &[("tsconfig.json", r#"{ "include": ["packages/*/src"] }"#), ("apps/portfolio/main.ts", "export {};")],
    "zirbana/resources.ts", None
)]
#[case::entry_file_that_cannot_import_it_yet(
    &[(PROJECT, r#"{ "files": ["src/index.ts"] }"#), ("apps/portfolio/src/index.ts", "export {};")],
    "src/zirbana/resources.ts", None
)]
#[case::project_of_javascript_alone(&[("apps/portfolio/jsconfig.json", r#"{ "include": ["lib"] }"#)], "lib/zirbana/resources.js", Some("jsconfig.json"))]
#[tokio::test]
async fn typescript_selects_a_root_that_compiles_the_app_file(#[case] files: &[(&str, &str)], #[case] expected: &str, #[case] project_file: Option<&str>) -> Result<(), Failure> {
    let (_temp, root) = project_tree(files)?;
    let (folder, app) = (root.join(FOLDER), app("node", FOLDER)?);
    let GeneratedFile { path, target } = located(source_tree(&root), &app).await?;
    assert_eq!(path, Path::new(FOLDER).join(expected), "project files {files:?}");
    let path = root.join(path);
    project_file.map_or(Ok(()), |config| {
        fs_err::create_dir_all(path.with_file_name(""))?;
        fs_err::write(&path, target.render(&app))?;
        let mut compiler = Command::new(Path::new(ROOT).join("node_modules/.bin/tsc"));
        let printed = passed(compiler.current_dir(&folder).args(["--noEmit", "--target", "esnext", "--module", "nodenext", "--listFiles", "--pretty", "false", "-p", config]))?;
        assert!(printed.lines().any(|file| Path::new(file) == path), "{config} omitted {} from its source files", path.display());
        Ok(())
    })
}

#[rstest]
#[case::distribution_name_beside_a_script("[project]\nname = \"My.App--Name\"", &["src/my_app_name/__init__.py", "main.py"], "src", "my_app_name")]
#[case::explicit_namespace(
    "[project]\nname = \"api\"\n\n[tool.uv.build-backend]\nmodule-root = \"lib\"\nmodule-name = \"company.service\"",
    &["src/api/__init__.py", "lib/company/service/__init__.py"], "lib", "company.service"
)]
#[case::source_folder_before_a_flat_package("[project]\nname = \"api\"", &["api/__init__.py", "src/api/__init__.py"], "src", "api")]
#[case::installed_package_nobody_wrote_yet("[build-system]\nbuild-backend = \"hatchling.build\"\n\n[project]\nname = \"my-api\"", &[], "src", "my_api")]
#[case::hatchling_wheel_target_overrides_build_defaults(
    "[project]\nname = \"api\"\n\n[tool.hatch.build]\npackages = [\"lib/core\"]\n\n[tool.hatch.build.targets.wheel]\npackages = [\"src/service\"]",
    &["src/api/__init__.py", "lib/core/__init__.py", "src/service/__init__.py"], "src", "service"
)]
#[case::package_only_the_backend_knows(
    "[build-system]\nbuild-backend = \"maturin\"\n\n[project]\nname = \"my-api\"\n\n[tool.maturin]\npython-source = \"python\"\nmodule-name = \"geo._native\"",
    &["python/geo/__init__.py", "tests/__init__.py"], "python", "geo"
)]
#[case::poetry_pattern_in_a_folder(
    "[tool.poetry]\nname = \"desk\"\npackages = [{ include = \"shop/**/*.py\", from = \"lib\" }]",
    &["src/desk/__init__.py", "lib/shop/__init__.py"], "lib", "shop"
)]
#[case::flit_module("[project]\nname = \"desk-tools\"\n\n[tool.flit.module]\nname = \"desk\"", &["src/desk_tools/__init__.py", "src/desk/__init__.py"], "src", "desk")]
#[case::setuptools_folder_of_a_package(
    "[project]\nname = \"desk\"\n\n[tool.setuptools]\npackages = [\"desk\", \"desk.app_resources\"]\npackage-dir = { desk = \"lib/desk\" }\n\n[build-system]",
    &["src/desk/__init__.py", "lib/desk/__init__.py"], "lib", "desk"
)]
#[case::setuptools_pattern("[project]\nname = \"desk\"\n\n[tool.setuptools.packages.find]\ninclude = [\"shop*\"]", &["src/desk/__init__.py", "shop/__init__.py"], "", "shop")]
#[case::published_import_before_a_private_helper(
    "[project]\nname = \"desk\"\nimport-names = [\"support; private\", \"planned\", \"billing\"]",
    &["src/support/__init__.py", "billing/__init__.py", "src/desk/__init__.py"], "", "billing"
)]
#[case::script_of_a_project_nobody_installs("[project]\nname = \"desk\"", &["main.py"], "", "")]
#[case::scripts_in_a_source_folder("[project]\nname = \"desk\"", &["src/main.py", "setup.py"], "src", "")]
#[case::project_uv_leaves_uninstalled("[build-system]\nbuild-backend = \"uv_build\"\n\n[project]\nname = \"desk\"\n\n[tool.uv]\npackage = false", &["main.py"], "", "")]
#[tokio::test]
async fn a_python_app_imports_its_resources_from_where_its_code_is(#[case] pyproject: &str, #[case] files: &[&str], #[case] import_root: &str, #[case] package: &str) -> Result<(), Failure> {
    let (_temp, root) = project_tree(&[(PYPROJECT, pyproject)])?;
    files.iter().try_for_each(|file| {
        let file = root.join(FOLDER).join(file);
        fs_err::create_dir_all(file.with_file_name(""))?;
        fs_err::write(file, "")
    })?;
    let app = app("python", FOLDER)?;
    let GeneratedFile { path, target } = located(source_tree(&root), &app).await?;
    let imports = Path::new(FOLDER).join(import_root);
    let expected = imports.join(package.replace('.', "/")).join("app_resources/__init__.py");
    assert_eq!(path, expected, "{pyproject}");
    let path = root.join(path);
    fs_err::create_dir_all(path.with_file_name(""))?;
    fs_err::write(path, target.render(&app))?;
    let module = format!("{package}.app_resources");
    let read = format!("import sys; sys.path.insert(0, sys.argv[1]); from {} import fixtures; print(fixtures.db.request['postgres']['extensions'][0])", module.trim_start_matches('.'));
    assert_eq!(passed(Command::new("python3").args(["-I", "-B", "-c", &read]).arg(root.join(imports)))?, "vector\n", "{pyproject}");
    Ok(())
}

#[tokio::test]
async fn a_python_folder_without_a_project_file_takes_the_resources_beside_its_scripts() -> Result<(), Failure> {
    let (_temp, root) = project_tree(&[("apps/portfolio/main.py", "")])?;
    assert_eq!(located(source_tree(&root), &app("python", FOLDER)?).await?.path, Path::new("apps/portfolio/app_resources/__init__.py"));
    Ok(())
}

#[tokio::test]
async fn csharp_namespaces_allow_an_app_to_reference_the_binding() -> Result<(), Failure> {
    let cases = [
        ("my-api.csproj", "", "my_api", "my_api.Resources"),
        ("3d.Api.csproj", "", "_3d.Api", "_3d.Api.Resources"),
        ("Api.csproj", "<PropertyGroup><RootNamespace>Studio.event</RootNamespace></PropertyGroup>", "Studio.@event", "Studio.event.Resources"),
    ];
    let bindings = join_all(cases.map(async |(filename, configuration, ..)| {
        let (_temp, root) = project_tree(&[])?;
        write_csproj(&root.join(filename), "Exe", configuration)?;
        let app = app("dotnet", filename)?;
        let GeneratedFile { path, target } = located(source_tree(&root), &app).await?;
        assert_eq!(path, Path::new("zirbana/Zirbana.g.cs"), "{filename}");
        Ok(target.render(&app))
    }))
    .await
    .into_iter()
    .collect::<Result<Vec<_>, Failure>>()?;
    let main = cases.map(|(_, _, qualified, _)| format!("System.Console.WriteLine(typeof({qualified}.Resources).FullName);")).join("\n");
    let (_temp, root) = project_tree(&[("Program.cs", &main)])?;
    core::iter::zip(cases, bindings).try_for_each(|((filename, ..), binding)| fs_err::write(root.join(filename).with_extension("cs"), binding))?;
    let project = root.join("Namespaces.csproj");
    write_csproj(&project, "Exe", "")?;
    let names = passed(&mut dotnet(&project)?)?;
    assert_eq!(names.lines().collect::<Vec<_>>(), cases.map(|(_, _, _, runtime)| runtime), "{cases:?}");
    Ok(())
}

// --- [DEPENDENCIES]

#[rstest]
#[case::cargo_dependency(&[(MANIFEST, cargo!("[dependencies]\nzirbana-resources = \"1\"")), MAIN], Library::Referenced)]
#[case::cargo_dependency_a_feature_turns_on(&[(MANIFEST, cargo!("[dependencies]\nzirbana-resources = { version = \"1\", optional = true }")), MAIN], Library::Embedded)]
#[case::cargo_dependency_of_one_platform(&[(MANIFEST, cargo!("[target.'cfg(windows)'.dependencies]\nzirbana-resources = \"1\"")), MAIN], Library::Embedded)]
#[case::cargo_dependency_under_another_name(&[(MANIFEST, cargo!("[dependencies]\nshared = { package = \"zirbana-resources\", version = \"1\" }")), MAIN], Library::Embedded)]
#[case::cargo_dependency_of_tests(&[(MANIFEST, cargo!("[dev-dependencies]\nzirbana-resources = \"1\"")), MAIN], Library::Embedded)]
#[case::nuget_package(&[(CSPROJ, csproj!(r#"<ItemGroup><PackageReference Include="Zirbana" Version="1.0.0" /></ItemGroup>"#))], Library::Referenced)]
#[case::csharp_project(&[(CSPROJ, csproj!(r#"<ItemGroup><ProjectReference Include="../Zirbana/Zirbana.csproj" /></ItemGroup>"#))], Library::Referenced)]
#[case::csharp_engine_which_brings_it(&[(CSPROJ, csproj!(r#"<ItemGroup><PackageReference Include="Zirbana.Engine" Version="1.0.0" /></ItemGroup>"#))], Library::Referenced)]
#[case::nuget_package_of_every_framework(&[(CSPROJ, frameworks!(r#"<ItemGroup><PackageReference Include="Zirbana" Version="1.0.0" /></ItemGroup>"#))], Library::Referenced)]
#[case::nuget_package_of_one_framework(
    &[(CSPROJ, frameworks!(r#"<ItemGroup Condition="'$(TargetFramework)' == 'net11.0'"><PackageReference Include="Zirbana" Version="1.0.0" /></ItemGroup>"#))],
    Library::Embedded
)]
#[tokio::test]
async fn an_app_shares_the_connection_types_it_can_always_import(#[case] files: &[(&str, &str)], #[case] shared: Library) -> Result<(), Failure> {
    let (_temp, root) = project_tree(files)?;
    let [(project, text), ..] = files else { return Err(Failure::Unplaced { project: root }) };
    let library = match located(source_tree(&root), &declared(project)?).await?.target {
        Target::Rust { library } | Target::CSharp { library, .. } => Some(library),
        Target::TypeScript | Target::JavaScript | Target::Python => None,
    };
    assert_eq!(library, Some(shared), "{text}");
    Ok(())
}

// --- [REFUSALS]

#[rstest]
#[case::missing_comma(&[(PROJECT, r#"{ "compilerOptions": { "rootDir": "src" "strict": true } }"#)], &["',' expected"])]
#[case::circular_base(&[(PROJECT, r#"{ "extends": "./a.json" }"#), ("apps/portfolio/a.json", r#"{ "extends": "./tsconfig.json" }"#)], &["Circular"])]
#[case::source_root_elsewhere(&[(PROJECT, r#"{ "compilerOptions": { "rootDir": "../../outside" } }"#)], &["`outside`", "`apps/portfolio/zirbana/resources.ts`"])]
#[case::setting_of_another_type(&[(PYPROJECT, "[project]\nname = \"api\"\n[tool.uv.build-backend]\nmodule-root = 3")], &["`tool.uv.build-backend.module-root`", "string"])]
#[case::installed_scripts_without_a_package(
    &[(PYPROJECT, "[build-system]\nbuild-backend = \"uv_build\"\n\n[project]\nname = \"desk\""), ("apps/portfolio/main.py", "")],
    &["no package", "`tool.uv.package = false`"]
)]
#[case::wheel_that_would_leave_the_file_out(
    &[(PYPROJECT, "[build-system]\nbuild-backend = \"setuptools.build_meta\"\n\n[tool.setuptools]\npackages = [\"desk\"]"), ("apps/portfolio/desk/__init__.py", "")],
    &["`desk.app_resources`", "`tool.setuptools.packages`"]
)]
#[case::compile_items_a_team_lists_itself(
    &[(CSPROJ, csproj!("<PropertyGroup><EnableDefaultCompileItems>false</EnableDefaultCompileItems></PropertyGroup>"))],
    &["apps/portfolio/zirbana/Zirbana.g.cs", "net11.0"]
)]
#[case::compile_item_one_framework_removes(
    &[(CSPROJ, frameworks!(r#"<ItemGroup Condition="'$(TargetFramework)' == 'net10.0'"><Compile Remove="zirbana/Zirbana.g.cs" /></ItemGroup>"#))],
    &["apps/portfolio/zirbana/Zirbana.g.cs", "net10.0"]
)]
#[case::namespace_of_each_framework(
    &[(CSPROJ, frameworks!("<PropertyGroup><RootNamespace>Studio.$(TargetFramework.Replace('.', '_'))</RootNamespace></PropertyGroup>"))],
    &["Studio.net10_0", "Studio.net11_0"]
)]
#[tokio::test]
async fn a_project_that_fits_no_app_file_is_refused_by_name_with_the_reason(#[case] files: &[(&str, &str)], #[case] words: &[&str]) -> Result<(), Failure> {
    let (_temp, root) = project_tree(files)?;
    let [(stated, text), ..] = files else { return Err(Failure::Unplaced { project: root }) };
    assert_matches!(
        located(source_tree(&root), &declared(stated)?).await,
        Err(Failure::Placed(ProjectError::Refused { project, reason })) if project == Path::new(stated) && words.iter().all(|word| reason.contains(word)),
        "{text}"
    );
    Ok(())
}

#[tokio::test]
async fn an_older_typescript_is_named_with_the_version_that_is_needed() -> Result<(), Failure> {
    let (_temp, root) = project_tree(&[(PROJECT, "{}"), ("node_modules/typescript/package.json", r#"{ "name": "typescript", "version": "5.9.2" }"#)])?;
    let refused = located(SourceTree { root: &root, .. }, &app("node", FOLDER)?).await;
    assert_matches!(refused, Err(Failure::Placed(ProjectError::Unavailable { reason, .. })) if ["7.1", "5.9.2"].iter().all(|version| reason.contains(version)));
    Ok(())
}

#[tokio::test]
async fn a_missing_program_is_named_with_the_way_to_get_it() -> Result<(), Failure> {
    let (_temp, root) = project_tree(&[(CSPROJ, "<Project/>")])?;
    let toolchain = Toolchain { path: Some(root.as_os_str()), .. };
    let missing = located(SourceTree { root: &root, toolchain, .. }, &declared(CSPROJ)?).await;
    assert_matches!(missing, Err(Failure::Placed(ProjectError::Unavailable { reason, .. })) if reason.contains("Install `dotnet`"));
    Ok(())
}

#[tokio::test]
async fn one_app_that_cannot_be_placed_hides_no_other_file() -> Result<(), Failure> {
    let (_temp, root) = project_tree(&[
        ("broken/tsconfig.json", "{}"),
        ("broken/node_modules/typescript/package.json", r#"{ "name": "typescript", "exports": { "./sync": "./sync.js" } }"#),
        ("broken/node_modules/typescript/sync.js", "throw new Error('no compiler here');"),
        ("refused/tsconfig.json", "{"),
        ("whole/tsconfig.json", "{}"),
    ])?;
    let apps = ["broken", "refused", "whole", "alias"].map(|name| {
        let path = if name == "alias" { "whole" } else { name };
        serde_path_to_error::deserialize::<_, App>(json!({ "id": format!("app:{name}"), "source": { "node": { "path": path } } }))
    });
    let apps = apps.into_iter().collect::<Result<Vec<_>, _>>()?;
    let located = source_tree(&root).locate(&apps).await?;
    let [(_, broken), (_, refused), (_, whole), (_, alias)] = located.as_slice() else { return Err(Failure::Unplaced { project: root }) };
    assert_matches!(broken, Err(ProjectError::Unavailable { reason, .. }) if reason.contains("no compiler here"));
    assert_matches!(refused, Err(ProjectError::Refused { project, .. }) if project == Path::new("refused/tsconfig.json"));
    assert_matches!(whole, Ok(GeneratedFile { path, .. }) if path == Path::new("whole/zirbana/resources.ts"));
    assert_matches!(alias, Err(ProjectError::Taken { holder, .. }) if holder == "app `whole`");
    Ok(())
}

// --- [WRITING]

#[rstest]
#[case::compiled_code_beside_it(&[("zirbana/__pycache__/resources.pyc", "")], true)]
#[case::file_of_ours_beside_a_rule_the_team_edited(&[("zirbana/resources.ts", "// Resources of app `portfolio`, written by `zirbana generate`.\n"), ("zirbana/.gitignore", "*.log\n")], true)]
#[case::file_of_the_team_that_quotes_our_heading(&[("zirbana/resources.ts", "import a from 'a';\n\n\nconst text = 'written by `zirbana generate`';\n")], false)]
#[tokio::test]
async fn a_file_is_replaced_when_the_engine_wrote_it(#[case] files: &[(&str, &str)], #[case] is_written: bool) -> Result<(), Failure> {
    let (_temp, root) = project_tree(files)?;
    let (app, path) = (app("node", ".")?, "zirbana/resources.ts");
    let written = source_tree(&root).write([(app.id.name(), path, "export {};\n".to_owned())]).await;
    let refused = written.as_ref().is_err_and(|(name, error)| name == app.id.name() && matches!(error, ProjectError::Taken { .. }));
    let is_new = fs_err::read_to_string(root.join(path)).is_ok_and(|text| text == "export {};\n");
    assert_eq!((is_new, refused), (is_written, !is_written), "{files:?}: {written:?}");
    Ok(())
}

#[tokio::test]
async fn a_folder_above_a_linked_app_is_found_behind_the_link() -> Result<(), Failure> {
    let (_temp, root) = project_tree(&[
        ("services/api/pyproject.toml", "[project]\nname = \"api\"\n\n[tool.uv.build-backend]\nmodule-root = \"../shared/src\""),
        ("services/shared/src/api/__init__.py", ""),
    ])?;
    fs_err::os::unix::fs::symlink("../services/api", root.join("apps/api"))?;
    let GeneratedFile { path, .. } = located(source_tree(&root), &app("python", "apps/api")?).await?;
    assert_eq!(path, Path::new("services/shared/src/api/app_resources/__init__.py"));
    Ok(())
}

#[tokio::test]
async fn runs_that_write_new_files_at_once_all_succeed_and_leave_each_whole() -> Result<(), Failure> {
    let (_temp, root) = project_tree(&[])?;
    let (app, text) = (app("node", ".")?, "whole ".repeat(2_000));
    let (tree, files) = (source_tree(&root), (0..256).map(|folder| format!("{folder}/resources.ts")).collect::<Vec<_>>());
    let runs = (0..4).flat_map(|_| &files).map(|file| tree.write([(app.id.name(), file, text.clone())]));
    let refused = join_all(runs).await.into_iter().filter_map(Result::err).map(|(_, error)| error.to_string()).collect::<Vec<_>>();
    let torn = files.iter().filter(|file| fs_err::read_to_string(root.join(file)).ok().as_ref() != Some(&text)).collect::<Vec<_>>();
    assert_eq!((refused, torn), (Vec::new(), Vec::new()));
    Ok(())
}
