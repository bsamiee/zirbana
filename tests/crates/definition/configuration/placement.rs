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
#[case::own_project(&[(PROJECT, "{ <root> }")], "", "src", "tsconfig.json")]
#[case::inherited(&[(PROJECT, r#"{ "extends": "../../base.json" }"#), ("base.json", "{ <root> }")], "${configDir}/", "src", "tsconfig.json")]
#[case::variant_of_a_project_without_files(&[(PROJECT, r#"{ "files": [] }"#), ("apps/portfolio/tsconfig.app.json", "{ <root> }")], "", "src", "tsconfig.app.json")]
#[case::referenced(&[(PROJECT, r#"{ "files": [], "references": [{ "path": "./worker" }] }"#), ("apps/portfolio/worker/tsconfig.json", "{ <root> }")], "", "worker/src", "worker/tsconfig.json")]
#[case::project_of_javascript_alone(&[("apps/portfolio/jsconfig.json", "{ <root> }")], "", "src", "jsconfig.json")]
#[tokio::test]
async fn an_app_file_stands_where_the_project_that_compiles_it_keeps_its_source(
    #[case] files: &[(&str, &str)],
    #[case] base: &str,
    #[case] source: &str,
    #[case] config: &str,
    #[values(r#""compilerOptions": { "rootDir": "<base>src" }"#, r#""include": ["<base>src", "<base>tests"]"#, r#""files": ["<base>src/main.ts"]"#)] stated: &str,
) -> Result<(), Failure> {
    let (statement, extension) = (stated.replace("<base>", base), if config == "jsconfig.json" { "js" } else { "ts" });
    let files = files.iter().map(|(file, text)| (*file, text.replace("<root>", &statement))).collect::<Vec<_>>();
    let (main, text) = (format!("{FOLDER}/{source}/main.ts"), format!("import {{ fixtures }} from './zirbana/resources.{extension}'; export const db = fixtures.db;"));
    let (_temp, root) = project_tree(&files.iter().map(|(file, text)| (*file, text.as_str())).chain(stated.contains("files").then_some((main.as_str(), text.as_str()))).collect::<Vec<_>>())?;
    let app = app("node", FOLDER)?;
    let GeneratedFile { path, target } = located(source_tree(&root), &app).await?;
    assert_eq!(path, Path::new(FOLDER).join(source).join("zirbana/resources").with_extension(extension), "{files:?}");
    let path = root.join(path);
    fs_err::create_dir_all(path.with_file_name(""))?;
    fs_err::write(&path, target.render(&app))?;
    let mut compiler = Command::new(Path::new(ROOT).join("node_modules/.bin/tsc"));
    let options = ["--noEmit", "--allowImportingTsExtensions", "--target", "esnext", "--module", "nodenext", "--listFiles", "--pretty", "false", "-p", config];
    let printed = passed(compiler.current_dir(root.join(FOLDER)).args(options))?;
    assert!(printed.lines().any(|file| Path::new(file) == path), "{config} omitted {} from its source files", path.display());
    Ok(())
}

#[rstest]
#[case::no_config(&[("apps/portfolio/tsconfig.tsbuildinfo", "stale compiler state")], "zirbana")]
#[case::folder_a_stricter_build_shares(&[(PROJECT, "{}"), ("apps/portfolio/tsconfig.build.json", r#"{ "compilerOptions": { "rootDir": "src" }, "include": ["src"] }"#)], "src/zirbana")]
#[case::app_beside_its_tooling(
    &[("apps/portfolio/tsconfig.app.json", r#"{ "include": ["src"] }"#), ("apps/portfolio/tsconfig.node.json", r#"{ "compilerOptions": { "rootDir": "config" }, "include": ["config/*.ts"] }"#)],
    "src/zirbana"
)]
#[case::app_before_the_package_it_references(
    &[(PROJECT, r#"{ "include": ["src"], "references": [{ "path": "../../packages/ui" }] }"#), ("packages/ui/tsconfig.json", r#"{ "compilerOptions": { "composite": true } }"#)],
    "src/zirbana"
)]
#[case::folder_a_workspace_project_includes(&[("tsconfig.json", r#"{ "include": ["apps/*/src"] }"#), ("apps/portfolio/src/main.ts", "")], "src/zirbana")]
#[case::workspace_project_that_leaves_the_app_out(&[("tsconfig.json", r#"{ "include": ["packages/*/src"] }"#), ("apps/portfolio/main.ts", "")], "zirbana")]
#[tokio::test]
async fn one_folder_is_chosen_where_several_projects_or_none_state_it(#[case] files: &[(&str, &str)], #[case] folder: &str) -> Result<(), Failure> {
    let (_temp, root) = project_tree(files)?;
    assert_eq!(located(source_tree(&root), &app("node", FOLDER)?).await?.path, Path::new(FOLDER).join(folder).join("resources.ts"), "{files:?}");
    Ok(())
}

#[rstest]
#[case::distribution("[project]\nname = 'Studio.-Geo'", &["src/studio_geo/style.css", "<root>studio_geo/__init__.py", "main.py"], &["src/", ""], "studio_geo")]
#[case::source_folder_first("[project]\nname = 'geo'", &["src/geo/__init__.py", "geo/__init__.py"], &["src/"], "geo")]
#[case::public_import(
    "[project]\nname = 'desk'\nimport-names = ['support; private', 'planned', 'geo']",
    &["src/desk/__init__.py", "src/support/__init__.py", "<root>geo/__init__.py"], &["src/", ""], "geo"
)]
#[case::uv(
    "[project]\nname = 'desk'\n[tool.uv.build-backend]\nmodule-root = '<root>'\nmodule-name = 'studio.geo'",
    &["src/desk/__init__.py", "<root>studio/geo/__init__.py"], &["lib/", ""], "studio.geo"
)]
#[case::hatchling(
    "[project]\nname = 'desk'\n[tool.hatch.build]\npackages = ['src/desk']\n[tool.hatch.build.targets.wheel]\npackages = ['<root>geo']",
    &["src/desk/__init__.py", "<root>geo/__init__.py"], &["lib/", ""], "geo"
)]
#[case::poetry("[tool.poetry]\nname = 'desk'\npackages = [{ include = 'geo/**/*.py', from = '<root>' }]", &["src/desk/__init__.py", "<root>geo/__init__.py"], &["lib/", ""], "geo")]
#[case::flit("[project]\nname = 'desk'\n[tool.flit.module]\nname = 'geo'", &["src/desk/__init__.py", "<root>geo/__init__.py"], &["src/", ""], "geo")]
#[case::setuptools_folder(
    "[build-system]\n[tool.setuptools]\npackages = ['geo', 'geo.app_resources']\npackage-dir = { geo = '<root>geo' }",
    &["src/geo/__init__.py", "<root>geo/__init__.py"], &["lib/", ""], "geo"
)]
#[case::setuptools_pattern("[project]\nname = 'desk'\n[tool.setuptools.packages.find]\ninclude = ['geo*']", &["src/desk/__init__.py", "<root>geo/__init__.py"], &["src/", ""], "geo")]
#[case::package_only_the_backend_knows(
    "[build-system]\n[project]\nname = 'desk'\n[tool.maturin]\npython-source = '<root>'",
    &["<root>geo/__init__.py", "tests/__init__.py"], &["python/", "src/", ""], "geo"
)]
#[case::package_nobody_wrote_yet("[build-system]\n[project]\nname = 'my-geo'", &[], &["src/"], "my_geo")]
#[case::scripts("[project]\nname = 'desk'", &["<root>main.py", "setup.py"], &["src/", ""], "")]
#[case::scripts_uv_leaves_uninstalled("[build-system]\n[project]\nname = 'desk'\n[tool.uv]\npackage = false", &["<root>main.py"], &["src/", ""], "")]
#[case::folder_without_a_project("", &["<root>main.py"], &["src/", ""], "")]
#[tokio::test]
async fn a_python_app_imports_its_resources_from_where_its_code_is(#[case] pyproject: &str, #[case] files: &[&str], #[case] roots: &[&str], #[case] package: &str) -> Result<(), Failure> {
    for import_root in roots {
        let stated = [(PYPROJECT.to_owned(), pyproject.replace("<root>", import_root))].into_iter().filter(|(_, text)| !text.is_empty());
        let code = files.iter().map(|file| (format!("{FOLDER}/{}", file.replace("<root>", import_root)), String::new()));
        let files = stated.chain(code).collect::<Vec<_>>();
        let (_temp, root) = project_tree(&files.iter().map(|(file, text)| (file.as_str(), text.as_str())).collect::<Vec<_>>())?;
        let app = app("python", FOLDER)?;
        let GeneratedFile { path, target } = located(source_tree(&root), &app).await?;
        let imports = Path::new(FOLDER).join(import_root);
        assert_eq!(path, imports.join(package.replace('.', "/")).join("app_resources/__init__.py"), "{files:?}");
        fs_err::create_dir_all(root.join(&path).with_file_name(""))?;
        fs_err::write(root.join(path), target.render(&app))?;
        let module = format!("{package}.app_resources");
        let read = format!("import sys; sys.path.insert(0, sys.argv[1]); from {} import fixtures; print(fixtures.db.request['postgres']['extensions'][0])", module.trim_start_matches('.'));
        assert_eq!(passed(Command::new("python3").args(["-I", "-B", "-c", &read]).arg(root.join(imports)))?, "vector\n", "{files:?}");
    }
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
#[case::csharp_project(&[(CSPROJ, csproj!(r#"<ItemGroup><ProjectReference Include="../Zirbana/Zirbana.csproj" /></ItemGroup>"#))], Library::Referenced)]
#[case::engine_package_of_every_framework(&[(CSPROJ, frameworks!(r#"<ItemGroup><PackageReference Include="Zirbana.Engine" Version="1.0.0" /></ItemGroup>"#))], Library::Referenced)]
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

#[rstest]
#[case::older_typescript(&[(PROJECT, "{}"), ("node_modules/typescript/package.json", r#"{ "name": "typescript", "version": "5.9.2" }"#)], &["7.1", "5.9.2"])]
#[case::no_dotnet(&[(CSPROJ, "<Project/>")], &["Install `dotnet`"])]
#[tokio::test]
async fn a_program_that_cannot_answer_is_named_with_what_is_needed(#[case] files: &[(&str, &str)], #[case] words: &[&str]) -> Result<(), Failure> {
    let (_temp, root) = project_tree(files)?;
    let toolchain = Toolchain { path: files.iter().any(|(file, _)| *file == CSPROJ).then_some(root.as_os_str()), .. };
    let refused = located(SourceTree { root: &root, toolchain, .. }, &declared(files.first().map_or("", |(file, _)| file))?).await;
    assert_matches!(refused, Err(Failure::Placed(ProjectError::Unavailable { reason, .. })) if words.iter().all(|word| reason.contains(word)));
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
    let (_temp, root) =
        project_tree(&[("services/api/pyproject.toml", "[project]\nname = \"api\"\n\n[tool.uv.build-backend]\nmodule-root = \"../shared/src\""), ("services/shared/src/api/__init__.py", "")])?;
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
