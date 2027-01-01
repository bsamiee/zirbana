use core::{array, assert_matches, iter};
use std::collections::BTreeSet;
use std::fs::Permissions;
use std::io::{self, ErrorKind};
use std::os::unix::fs::PermissionsExt;
use std::path::{Path, PathBuf};
use std::process::Command;
use std::time::SystemTime;

use futures::future::join_all;
use itertools::Itertools;
use rstest::rstest;
use serde_json::{Value, json};
use tempfile::TempDir;
use walkdir::{DirEntry, WalkDir};
use zirbana::Document;
use zirbana_configuration::{Language, Library, Reader, SourceTree, WriteError, Written};
use zirbana_declarations::{App, Process, Source, Unnamed, app, backend, dotnet, files, image, node, openapi, python, queue, rust, secret};
use zirbana_project_tests::document;

use crate::programs::{Failure, Project, ROOT, application, consumer, reader, write};

// --- [VALUES] --------------------------------------------------------------------------

const FOLDER: &str = "apps/portfolio";

macro_rules! csproj {
    ($frameworks:literal, $more:literal) => {
        concat!(r#"<Project Sdk="Microsoft.NET.Sdk"><PropertyGroup><TargetFrameworks>"#, $frameworks, "</TargetFrameworks></PropertyGroup>", $more, "</Project>")
    };
}

macro_rules! cargo {
    ($($more:literal),+) => {
        concat!("[workspace]\n\n[package]\nname = \"portfolio\"\nversion = \"0.1.0\"\nedition = \"2024\"\n", $($more),+)
    };
}

macro_rules! package {
    ($dependencies:literal) => {
        concat!("[[package]]\nname = \"company-records\"\nversion = \"1.0.0\"\n", $dependencies, "\n")
    };
}

const RECORDS: (&str, &str) = ("pyproject.toml", "[project]\nname = \"desk\"\ndependencies = [\"Company_Records>=1\"]");
const REQUIREMENTS: [(&str, &str); 2] = [("pyproject.toml", "[project]\nname = \"desk\""), ("requirements.txt", "zirbana==1.0.0 --hash=sha256:00\n")];
const COMPANY: (&str, &str) = ("Api.csproj", csproj!("net11.0", r#"<ItemGroup><PackageReference Include="Company.Records" Version="1.0.0" /></ItemGroup>"#));
const ORDERS: (&str, &str) = ("Api.csproj", csproj!("net11.0", r#"<ItemGroup><ProjectReference Include="../orders/Orders.csproj" /></ItemGroup>"#));

// --- [TYPES] ---------------------------------------------------------------------------

#[derive(Debug, Clone, Copy)]
enum Fate {
    Removed,
    Moved,
    Image,
}

// --- [OPERATIONS] ----------------------------------------------------------------------

async fn located(files: &[(&str, &str)], app: App) -> Result<Reader, Failure> {
    let ((_temp, root), document) = (tree(files)?, compiled([app])?);
    let reader = build_tree(&root, &document).locate(&document.apps).await?.pop().map(|(_, reader)| reader).transpose()?;
    reader.ok_or(Failure::Unplaced { project: root })
}

// --- [FIXTURES] ------------------------------------------------------------------------

fn tree(files: &[(&str, &str)]) -> io::Result<(TempDir, PathBuf)> {
    let temp = TempDir::new()?;
    let root = fs_err::canonicalize(temp.path())?;
    fs_err::create_dir_all(root.join(FOLDER))?;
    write(&root.join(FOLDER), files.iter().copied())?;
    Ok((temp, root))
}

const fn source_tree<'tree>(root: &'tree Path, document: &'tree Document) -> SourceTree<'tree> { SourceTree { root, document, .. } }
fn build_tree<'tree>(root: &'tree Path, document: &'tree Document) -> SourceTree<'tree> { SourceTree { root: Path::new(ROOT), document, build_root: Some(root), .. } }

fn portfolio(files: &[(&str, &str)]) -> App {
    match files.first().map_or_default(|(path, _)| *path) {
        "Cargo.toml" => app("portfolio", rust(FOLDER)),
        "Api.csproj" => app("portfolio", dotnet(format!("{FOLDER}/Api.csproj"))),
        "main.py" | "pyproject.toml" => app("portfolio", python(FOLDER)),
        _ => app("portfolio", node(FOLDER)),
    }
}

fn compiled<const N: usize>(apps: [App; N]) -> io::Result<Document> { document(&backend("readers").apps(apps)) }

// --- [TESTS] ---------------------------------------------------------------------------

// --- [LANGUAGES]

#[rstest]
#[case::with_a_folder_that_an_inherited_config_includes_before_it_exists(&[
    ("tsconfig.json", r#"{ "extends": "../../tsconfig.base.json" }"#),
    ("../../tsconfig.base.json", r#"{ "include": ["${configDir}/src", "${configDir}/tests"] }"#),
])]
#[case::with_a_variant_for_itself_beside_one_for_its_tools(&[
    ("tsconfig.json", r#"{ "files": [] }"#),
    ("tsconfig.app.json", r#"{ "include": ["src"] }"#),
    ("tsconfig.node.json", r#"{ "include": ["config/*.ts"] }"#),
    ("config/setup.ts", ""),
])]
#[case::whose_code_stands_in_a_project_it_references(&[
    ("tsconfig.json", r#"{ "files": [], "references": [{ "path": "./worker" }] }"#),
    ("worker/tsconfig.json", r#"{ "compilerOptions": { "composite": true }, "include": ["src"] }"#),
])]
#[case::beside_a_package_it_references(&[
    ("tsconfig.json", r#"{ "compilerOptions": { "rootDir": "src" }, "references": [{ "path": "../../packages/ui" }] }"#),
    ("../../packages/ui/tsconfig.json", r#"{ "compilerOptions": { "composite": true }, "include": ["*.ts"] }"#),
    ("../../packages/ui/button.ts", ""),
])]
#[case::whose_two_composite_projects_share_a_folder(&[
    ("tsconfig.server.json", r#"{ "compilerOptions": { "composite": true }, "include": ["server", "shared"] }"#),
    ("tsconfig.worker.json", r#"{ "compilerOptions": { "composite": true }, "include": ["shared", "worker"] }"#),
])]
#[case::with_an_entry_file_alone(&[("tsconfig.worker.json", r#"{ "files": ["worker/main.ts"] }"#), ("worker/main.ts", "import './zirbana/resources.js';\n")])]
#[case::in_the_project_of_its_workspace(&[("../../tsconfig.json", r#"{ "include": ["apps/*/src"] }"#), ("src/main.ts", "")])]
#[case::of_javascript_alone(&[("jsconfig.json", r#"{ "include": ["lib"] }"#)])]
#[tokio::test]
async fn a_node_app_finds_its_file_where_a_project_of_it_compiles_it(#[case] files: &[(&str, &str)]) -> Result<(), Failure> {
    let ((_temp, root), document) = (tree(files)?, compiled([portfolio(files)])?);
    let [(_, reader)] = build_tree(&root, &document).locate(&document.apps).await?.into_iter().collect_array().ok_or_else(|| Failure::Unplaced { project: root.clone() })?;
    let file = root.join(reader?.path);
    write(&root, [(&file, "export {};\n")])?;
    let configs = files.iter().map(|(path, _)| *path).filter(|path| Path::new(path).extension().is_some_and(|extension| extension == "json"));
    let listed = configs.map(|config| {
        let mut compiler = Command::new(Path::new(ROOT).join("node_modules/.bin/tsc"));
        let compiler = compiler.current_dir(root.join(FOLDER)).args(["--noEmit", "--target", "esnext", "--module", "nodenext", "--listFiles", "--pretty", "false", "-p", config]);
        Ok(String::from_utf8_lossy(&compiler.output()?.stdout).into_owned())
    });
    let listed = listed.collect::<io::Result<Vec<_>>>()?.concat();
    assert!(listed.lines().any(|line| Path::new(line) == file), "no project of {files:?} compiles {}, only:\n{listed}", file.display());
    Ok(())
}

#[rstest]
#[case::checks_that_a_folder_above_states("../../jsconfig.json", r#"{ "compilerOptions": { "checkJs": true }, "include": ["apps"] }"#, node(FOLDER).into(), Some("jsconfig.json"))]
#[case::checks_above_that_leave_the_app_out("../../jsconfig.json", r#"{ "compilerOptions": { "checkJs": true }, "include": ["packages"] }"#, node(FOLDER).into(), None)]
#[case::checks_that_allow_it("jsconfig.json", r#"{ "compilerOptions": { "checkJs": true, "allowImportingTsExtensions": true } }"#, node(FOLDER).into(), None)]
#[case::scripts_nobody_checks("jsconfig.json", "{}", node(FOLDER).into(), None)]
#[case::site_whose_reader_is_a_script("jsconfig.json", r#"{ "compilerOptions": { "checkJs": true } }"#, files("dist").from_(node(FOLDER)).into(), None)]
#[tokio::test]
async fn a_javascript_project_is_named_when_it_refuses_the_files_it_has_to_import(#[case] config: &str, #[case] text: &str, #[case] source: Source, #[case] want: Option<&str>) -> Result<(), Failure> {
    let reader = located(&[(config, text), ("main.js", "")], app("portfolio", source)).await?;
    assert_eq!((reader.language, reader.incomplete_config.as_deref()), (Language::JavaScript, want.map(Path::new)), "{text}");
    Ok(())
}

#[rstest]
#[case::folder_that_a_stricter_build_shares(
    &[("tsconfig.json", "{}"), ("tsconfig.build.json", r#"{ "compilerOptions": { "rootDir": "src" }, "include": ["src"] }"#)], "src/zirbana/resources.ts"
)]
#[case::source_folder_before_a_flat_package(
    &[("pyproject.toml", "[project]\nname = \"My.App--Name\""), ("my_app_name/__init__.py", ""), ("src/my_app_name/__init__.py", ""), ("main.py", "")],
    "src/my_app_name/app_resources/__init__.py"
)]
#[case::module_that_uv_builds_from_a_list(
    &[
        ("pyproject.toml", "[project]\nname = \"api\"\n\n[tool.uv.build-backend]\nmodule-root = \"lib\"\nmodule-name = [\"company.jobs\", \"company.service\"]"),
        ("src/api/__init__.py", ""),
        ("lib/company/service/__init__.py", ""),
    ],
    "lib/company/service/app_resources/__init__.py"
)]
#[case::poetry_package_that_reaches_the_wheel(
    &[
        ("pyproject.toml", "[tool.poetry]\nname = \"api\"\npackages = [{ include = \"legacy\", format = \"sdist\" }, { include = \"core\", from = \"lib\", format = [\"sdist\", \"wheel\"] }]"),
        ("legacy/__init__.py", ""),
        ("lib/core/__init__.py", ""),
    ],
    "lib/core/app_resources/__init__.py"
)]
#[case::hatchling_wheel_before_its_build_defaults(
    &[
        ("pyproject.toml", "[project]\nname = \"api\"\n\n[tool.hatch.build]\npackages = [\"lib/core\"]\n\n[tool.hatch.build.targets.wheel]\npackages = [\"src/service\"]"),
        ("src/api/__init__.py", ""),
        ("lib/core/__init__.py", ""),
        ("src/service/__init__.py", ""),
    ],
    "src/service/app_resources/__init__.py"
)]
#[case::package_only_the_backend_knows(
    &[
        ("pyproject.toml", "[build-system]\nbuild-backend = \"maturin\"\n\n[project]\nname = \"my-api\"\n\n[tool.maturin]\npython-source = \"python\""),
        ("python/geo/__init__.py", ""),
        ("tests/__init__.py", ""),
    ],
    "python/geo/app_resources/__init__.py"
)]
#[case::scripts_in_a_source_folder(&[("pyproject.toml", "[project]\nname = \"desk\""), ("src/main.py", ""), ("setup.py", "")], "src/app_resources/__init__.py")]
#[case::poetry_package_nobody_wrote_yet(&[("pyproject.toml", "[tool.poetry]\nname = \"my-api\"")], "src/my_api/app_resources/__init__.py")]
#[case::project_uv_leaves_uninstalled(
    &[("pyproject.toml", "[build-system]\n\n[project]\nname = \"desk\"\n\n[tool.poetry]\n\n[tool.uv]\npackage = false"), ("main.py", "")], "app_resources/__init__.py"
)]
#[case::scripts_without_a_project(&[("main.py", "")], "app_resources/__init__.py")]
#[case::default_binary(&[("Cargo.toml", cargo!("default-run = \"import\"\n")), ("src/main.rs", ""), ("src/bin/import.rs", "")], "src/bin/resources/mod.rs")]
#[case::library_before_binaries(&[("Cargo.toml", cargo!("[lib]\npath = \"src/core/lib.rs\"\n")), ("src/main.rs", ""), ("src/core/lib.rs", "")], "src/core/resources/mod.rs")]
#[case::library_for_other_languages(&[("Cargo.toml", cargo!("[lib]\ncrate-type = [\"cdylib\"]\n")), ("src/lib.rs", "")], "src/resources/mod.rs")]
#[case::binary_beside_a_library_it_cannot_link(
    &[("Cargo.toml", cargo!("[lib]\ncrate-type = [\"cdylib\"]\n")), ("src/lib.rs", ""), ("src/bin/import.rs", "")], "src/bin/resources/mod.rs"
)]
#[tokio::test]
async fn an_app_finds_its_file_beside_the_code_that_imports_it(#[case] files: &[(&str, &str)], #[case] want: &str) -> Result<(), Failure> {
    assert_eq!(located(files, portfolio(files)).await?.path, Path::new(FOLDER).join(want), "{files:?}");
    Ok(())
}

// --- [IMPORTS]

#[rstest]
#[case::cargo_dependency(&[("Cargo.toml", cargo!("[dependencies]\nzirbana-resources = \"1\"")), ("src/main.rs", "")], "zirbana-resources", true)]
#[case::cargo_dependencies_the_app_can_lack_or_calls_otherwise(
    &[
        (
            "Cargo.toml",
            cargo!(
                "[dependencies]\nzirbana-resources = { version = \"1\", optional = true }\nshared = { package = \"zirbana-resources\", version = \"1\" }\n",
                "[target.'cfg(windows)'.dependencies]\nzirbana-resources = \"1\"\n[dev-dependencies]\nzirbana-resources = \"1\""
            ),
        ),
        ("src/main.rs", ""),
    ],
    "zirbana-resources", false
)]
#[case::csharp_library_in_the_repository(
    &[("Api.csproj", csproj!("", r#"<PropertyGroup><TargetFramework>net11.0</TargetFramework></PropertyGroup><ItemGroup><ProjectReference Include="../Zirbana/Zirbana.csproj" /></ItemGroup>"#))],
    "Zirbana", true
)]
#[case::csharp_engine_which_brings_it(
    &[("Api.csproj", csproj!("net10.0;net11.0", r#"<ItemGroup><PackageReference Include="Zirbana.Engine" Version="1.0.0" /></ItemGroup>"#))],
    "Zirbana", true
)]
#[case::nuget_package_of_one_framework(
    &[("Api.csproj", csproj!("net10.0;net11.0", r#"<ItemGroup Condition="'$(TargetFramework)' == 'net11.0'"><PackageReference Include="Zirbana" Version="1.0.0" /></ItemGroup>"#))],
    "Zirbana", false
)]
#[case::nuget_package_that_a_project_passes_on(
    &[ORDERS, ("../orders/Orders.csproj", csproj!("net11.0", r#"<ItemGroup><PackageReference Include="Zirbana" Version="1.0.0" /></ItemGroup>"#))],
    "Zirbana", true
)]
#[case::nuget_package_that_a_project_keeps_to_itself(
    &[ORDERS, ("../orders/Orders.csproj", csproj!("net11.0", r#"<ItemGroup><PackageReference Include="Zirbana" Version="1.0.0" PrivateAssets="all" /></ItemGroup>"#))],
    "Zirbana", false
)]
#[case::nuget_package_that_another_brings(
    &[COMPANY, ("obj/project.assets.json", r#"{ "version": 4, "targets": { "net11.0": { "Zirbana/1.0.0": { "type": "package", "compile": { "lib/net10.0/Zirbana.dll": {} } } } },
        "project": { "restore": { "sources": { "feed": {}, "feed": {} } } } }"#)],
    "Zirbana", true
)]
#[case::nuget_package_that_another_keeps_out_of_compilation(
    &[COMPANY, ("obj/project.assets.json", r#"{ "version": 4, "targets": { "net11.0": { "Zirbana/1.0.0": { "type": "package", "compile": { "lib/net10.0/_._": {} } } } } }"#)],
    "Zirbana", false
)]
#[case::npm_dependency_of_the_workspace(&[("../../package.json", r#"{ "dependencies": { "zirbana": "workspace:*" } }"#)], "zirbana", true)]
#[case::npm_library_whose_app_brings_it(&[("package.json", r#"{ "peerDependencies": { "zirbana": "^1" } }"#)], "zirbana", true)]
#[case::npm_dependency_that_stays_out_of_production(
    &[("package.json", r#"{ "devDependencies": { "zirbana": "^1" }, "optionalDependencies": { "zirbana": "^1" } }"#)],
    "zirbana", false
)]
#[case::python_dependency(&[("pyproject.toml", "[project]\nname = \"desk\"\ndependencies = [\"httpx\", \"Zirbana[jobs]>=1\"]")], "zirbana", true)]
#[case::poetry_dependency(
    &[("pyproject.toml", "[tool.poetry]\nname = \"desk\"\n\n[tool.poetry.dependencies]\nzirbana = { version = \"^1\", extras = [\"jobs\"] }")],
    "zirbana", true
)]
#[case::python_dependencies_an_installation_can_lack(
    &[(
        "pyproject.toml",
        concat!(
            "[project]\nname = \"desk\"\ndependencies = [\"zirbana; sys_platform == 'linux'\"]\n\n[dependency-groups]\ndev = [\"zirbana\"]\n\n",
            "[tool.poetry.dependencies]\nzirbana = { version = \"^1\", optional = true }"
        )
    )],
    "zirbana", false
)]
#[case::locked_for_a_workspace(&[RECORDS, ("../../uv.lock", package!("dependencies = [{ name = \"zirbana\" }]"))], "zirbana", true)]
#[case::locked_for_one_platform(&[RECORDS, ("../../uv.lock", package!("dependencies = [{ name = \"zirbana\", marker = \"sys_platform == 'linux'\" }]"))], "zirbana", false)]
#[case::locked_by_poetry(&[RECORDS, ("poetry.lock", package!("[package.dependencies]\nzirbana = \"^1\""))], "zirbana", true)]
#[case::locked_for_every_installer(&[RECORDS, ("pylock.toml", "[[packages]]\nname = \"company-records\"\n\n[[packages]]\nname = \"zirbana\"\n")], "zirbana", true)]
#[case::locked_for_every_installer_on_one_platform(&[RECORDS, ("pylock.toml", "[[packages]]\nname = \"zirbana\"\nmarker = \"sys_platform == 'linux'\"\n")], "zirbana", false)]
#[case::requirements_that_a_build_installs(&REQUIREMENTS, "zirbana", true)]
#[case::requirements_beside_a_lockfile(&[REQUIREMENTS[0], REQUIREMENTS[1], ("uv.lock", package!(""))], "zirbana", false)]
#[case::requirements_below_the_lockfile_of_a_workspace(&[REQUIREMENTS[0], REQUIREMENTS[1], ("../../uv.lock", package!(""))], "zirbana", true)]
#[case::cargo_feature_that_a_default_one_enables(
    &[("Cargo.toml", cargo!("[features]\ndefault = [\"messages\"]\nmessages = [\"serde/derive\"]\n\n[dependencies]\nserde = \"1\"")), ("src/main.rs", "")],
    "serde/derive", true
)]
#[case::pinned_patch_of_the_release_that_a_client_is_written_for(&[("Cargo.toml", cargo!("[dependencies]\nprost = \"=0.14.2\"\n")), ("src/main.rs", "")], "prost", true)]
#[case::range_within_that_release(&[("Cargo.toml", cargo!("[dependencies]\nprost = \">=0.14.3, <0.15\"\n")), ("src/main.rs", "")], "prost", true)]
#[case::earlier_release(&[("Cargo.toml", cargo!("[dependencies]\nprost = \"0.13\"\n")), ("src/main.rs", "")], "prost", false)]
#[case::extensions_that_a_compiler_would_write_out(&[("tsconfig.json", "{}")], "allowImportingTsExtensions", false)]
#[case::extensions_in_a_project_that_is_only_checked(
    &[("tsconfig.json", r#"{ "compilerOptions": { "noEmit": true, "allowImportingTsExtensions": true } }"#)], "allowImportingTsExtensions", true
)]
#[case::extensions_that_a_compiler_rewrites(&[("tsconfig.json", r#"{ "compilerOptions": { "rewriteRelativeImportExtensions": true } }"#)], "allowImportingTsExtensions", true)]
#[tokio::test]
async fn generated_files_import_what_the_app_always_has(#[case] files: &[(&str, &str)], #[case] import: &str, #[case] is_certain: bool) -> Result<(), Failure> {
    assert_eq!(located(files, portfolio(files)).await?.features.contains(import), is_certain, "`{import}` in {files:?}");
    Ok(())
}

// --- [REFUSALS]

#[rstest]
#[case::failed_evaluation(r#"echo "${feed%%;*}"; echo "$password" >&2; exit 7"#)]
#[case::malformed_reply(r#"echo "{\"$password\":0,\"$password\":1}""#)]
#[case::excluded_reader(r#"echo "{\"Properties\":{\"TargetFramework\":\"$password\",\"TargetFrameworks\":\"\"},\"Items\":{}}""#)]
#[tokio::test]
async fn private_feed_components_cannot_change_a_discovery_diagnostic(#[case] reply: &str) -> Result<(), Failure> {
    let script = format!("#!/bin/sh\nfeed=$NuGetPackageSourceCredentials_feed\npassword=${{feed##*=}}\n: > \"$password\"\n{reply}\n");
    let (_temp, root) = tree(&[("Api.csproj", "<Project/>"), ("dotnet", &script)])?;
    let folder = root.join(FOLDER);
    fs_err::set_permissions(folder.join("dotnet"), Permissions::from_mode(0o700))?;
    let path = Path::new(FOLDER).join("Api.csproj");
    let document = compiled([app("portfolio", dotnet(format!("{FOLDER}/Api.csproj")).secrets("NuGetPackageSourceCredentials_feed", secret(Unnamed)))])?;
    let tree = SourceTree { path: Some(folder.as_os_str()), ..source_tree(&root, &document) };
    let diagnostic = async |user: &str, password: &str| {
        let feed = format!("Username={user};Password={password}");
        let result = SourceTree { secret: Some(&|_, _| Some(feed.clone())), ..tree }.locate(&document.apps).await?;
        fs_err::remove_file(folder.join(password))?;
        match result.into_iter().next() {
            Some((_, Err(refused))) if refused.path == path => Ok((refused.kind, refused.reason)),
            Some((_, Err(error))) => Err(Failure::Placed(error)),
            _ => Err(Failure::Unplaced { project: path.clone() }),
        }
    };
    assert_eq!(diagnostic("alice", "first").await?, diagnostic("bob", "second").await?);
    Ok(())
}

#[rstest]
#[case::projects_that_could_each_compile_it(
    &[("tsconfig.server.json", r#"{ "include": ["server"] }"#), ("tsconfig.worker.json", r#"{ "include": ["worker"] }"#)],
    &["tsconfig.server.json", "tsconfig.worker.json"]
)]
#[case::source_root_elsewhere(&[("tsconfig.json", r#"{ "compilerOptions": { "rootDir": "../../outside" } }"#)], &["`outside`", "`apps/portfolio/zirbana/resources.ts`"])]
#[case::installed_scripts_without_a_package(&[("pyproject.toml", "[build-system]\n\n[project]\nname = \"desk\""), ("main.py", "")], &["no package", "`tool.uv.package = false`"])]
#[case::scripts_that_poetry_would_install_without_a_package(&[("pyproject.toml", "[tool.poetry]\nname = \"desk\""), ("main.py", "")], &["no package", "`tool.poetry.package-mode = false`"])]
#[case::wheel_that_would_leave_it_out(
    &[("pyproject.toml", "[build-system]\n\n[tool.setuptools]\npackages = [\"desk\"]"), ("desk/__init__.py", "")],
    &["`desk.app_resources`", "`tool.setuptools.packages`"]
)]
#[case::module_of_its_name_in_python(&[("main.py", ""), ("app_resources.py", "")], &["the Python module", "app_resources.py"])]
#[case::malformed_package_manifest(&[("package.json", "{")], &["no package manifest"])]
#[case::malformed_python_project(&[("pyproject.toml", "[project")], &["no TOML"])]
#[case::python_project_in_another_form(&[("pyproject.toml", "[project]\nname = 1")], &["`project.name`"])]
#[case::workspace_without_a_package(
    &[("Cargo.toml", "[workspace]\nmembers = [\"geo\"]\n"), ("geo/Cargo.toml", "[package]\nname = \"geo\"\n"), ("geo/src/lib.rs", "")],
    &["no package", "geo"]
)]
#[case::crate_with_a_module_of_its_name(&[("Cargo.toml", cargo!("")), ("src/main.rs", ""), ("src/resources.rs", "")], &["its own module", "src/resources.rs"])]
#[case::several_binaries(&[("Cargo.toml", cargo!("")), ("src/main.rs", ""), ("src/bin/import.rs", "")], &["`bin`", "portfolio", "import"])]
#[case::crate_with_a_library_of_its_name(&[("Cargo.toml", cargo!("[lib]\nname = \"resources\"\n")), ("src/lib.rs", "")], &["its library"])]
#[case::crate_with_a_dependency_of_its_name(
    &[("Cargo.toml", cargo!("[dependencies]\nresources = { package = \"tiles\", version = \"1\" }\n")), ("src/main.rs", "")],
    &["its dependency `tiles`"]
)]
#[case::compile_item_one_framework_removes(
    &[("Api.csproj", csproj!("net10.0;net11.0", r#"<ItemGroup Condition="'$(TargetFramework)' == 'net10.0'"><Compile Remove="zirbana/Zirbana.g.cs" /></ItemGroup>"#))],
    &["apps/portfolio/zirbana/Zirbana.g.cs", "net10.0"]
)]
#[case::crate_that_cannot_derive_its_messages(
    &[("Cargo.toml", cargo!("[dependencies]\nserde = \"1\"")), ("src/main.rs", "")], &["`derive`"], json!({ "type": "string" })
)]
#[case::crate_without_the_type_of_any_json(
    &[("Cargo.toml", cargo!("[dependencies]\nserde = { version = \"1\", features = [\"derive\"] }")), ("src/main.rs", "")], &["`serde_json`"], json!({ "type": "array" })
)]
#[tokio::test]
async fn a_project_that_cannot_hold_or_compile_the_file_is_told_why(#[case] files: &[(&str, &str)], #[case] words: &[&str], #[case(opt)] message: Option<Value>) {
    let app = message.into_iter().fold(portfolio(files), |app, message| app.resources("sent", queue(Unnamed).message(message)));
    let refused = located(files, app).await;
    assert_matches!(refused, Err(Failure::Placed(refused)) if refused.path.starts_with(FOLDER) && words.iter().all(|word| refused.reason.contains(word)), "{files:?}");
}

#[rstest]
#[case::binary_the_crate_lacks(rust(FOLDER).bin("absent").into(), "no binary `absent`")]
#[case::project_file_of_no_language(dotnet(format!("{FOLDER}/Build.proj")).into(), "`.csproj`")]
#[tokio::test]
async fn a_source_that_names_what_has_no_reader_is_told_what_to_name(#[case] source: Source, #[case] reason: &str) {
    let refused = located(&[("Cargo.toml", cargo!("")), ("src/main.rs", ""), ("Build.proj", "<Project/>")], app("portfolio", source)).await;
    assert_matches!(refused, Err(Failure::Placed(refused)) if refused.kind == ErrorKind::InvalidInput && refused.reason.contains(reason), "{reason}");
}

#[tokio::test]
async fn a_package_list_without_the_clients_is_refused_when_the_calling_app_is_read_alone() -> Result<(), Failure> {
    let (_temp, root) = tree(&[("pyproject.toml", "[build-system]\n\n[tool.setuptools]\npackages = [\"desk\", \"desk.app_resources\"]"), ("desk/__init__.py", "")])?;
    let api = app("api", node("apps/api")).processes("orders", Process::new().port(8000).api(openapi("orders.yaml")));
    let caller = app("portfolio", python(FOLDER)).resources("orders", api.select("orders"));
    let document = compiled([api, caller])?;
    let located = build_tree(&root, &document).locate(document.apps.iter().filter(|app| app.id.name().as_ref() == "portfolio")).await?;
    assert_matches!(located.as_slice(), [(_, Err(refused))] if refused.reason.contains("`desk.app_resources.clients`"));
    Ok(())
}

#[rstest]
#[case::node(node("apps/absent").into())]
#[case::python(python("apps/absent").into())]
#[case::static_files(files("apps/absent").into())]
#[tokio::test]
async fn a_folder_that_does_not_exist_is_named_and_not_made(#[case] source: Source) {
    assert_matches!(located(&[], app("portfolio", source)).await, Err(Failure::Placed(absent)) if absent.path.starts_with("apps/absent") && absent.kind == ErrorKind::NotFound);
}

#[tokio::test]
async fn a_csharp_project_without_its_build_secret_is_refused_and_one_in_another_language_needs_no_file() -> Result<(), Failure> {
    let (_temp, root) = tree(&[("Api.csproj", "<Project/>"), ("functional/Api.fsproj", "<Project/>")])?;
    let [typed, functional] = ["Api.csproj", "functional/Api.fsproj"].map(|project| dotnet(format!("{FOLDER}/{project}")).secrets("FEED", secret(Unnamed)));
    let document = compiled([app("typed", typed), app("functional", functional)])?;
    let located = build_tree(&root, &document).locate(&document.apps).await?;
    assert_matches!(located.as_slice(), [(app, Err(refused))] if app.id.name().as_ref() == "typed" && refused.reason.contains("build secret `FEED`"));
    Ok(())
}

#[tokio::test]
async fn a_missing_tool_is_named_with_the_way_to_get_it() -> Result<(), Failure> {
    let files = [("Api.csproj", "<Project/>")];
    let ((_temp, root), document) = (tree(&files)?, compiled([portfolio(&files)])?);
    let located = SourceTree { path: Some("/absent".as_ref()), ..source_tree(&root, &document) }.locate(&document.apps).await?;
    assert_matches!(located.as_slice(), [(_, Err(unavailable))] if unavailable.kind == ErrorKind::Other && unavailable.reason.contains("Install `dotnet`"));
    Ok(())
}

#[tokio::test]
async fn an_app_that_cannot_be_placed_hides_no_other_and_two_apps_never_share_a_file() -> Result<(), Failure> {
    let (_temp, root) = tree(&[
        ("broken/tsconfig.json", "{}"),
        ("broken/node_modules/typescript/package.json", r#"{ "name": "typescript", "exports": { "./sync": "./sync.js" } }"#),
        ("broken/node_modules/typescript/sync.js", "throw new Error('no compiler here');"),
        ("refused/tsconfig.json", "{"),
        ("whole/tsconfig.json", "{}"),
        ("bins/Cargo.toml", cargo!("")),
        ("bins/src/bin/first.rs", ""),
        ("bins/src/bin/second.rs", ""),
    ])?;
    fs_err::os::unix::fs::symlink("whole", root.join(FOLDER).join("linked"))?;
    let [broken, refused, whole, alias] = [("broken", "broken"), ("refused", "refused"), ("whole", "whole"), ("alias", "linked")].map(|(name, folder)| app(name, node(format!("{FOLDER}/{folder}"))));
    let [first, second] = ["first", "second"].map(|bin| app(bin, rust(format!("{FOLDER}/bins")).bin(bin)));
    let document = compiled([broken, refused, whole, alias, first, second])?;
    let located = build_tree(&root, &document).locate(&document.apps).await?;

    let found = located.iter().map(|(_, reader)| reader.as_ref().map(|reader| reader.path.clone()).map_err(|error| (error.kind, error.path.clone()))).collect_vec();
    let [broken, refused, whole, bins] = ["broken/tsconfig.json", "refused/tsconfig.json", "whole/zirbana/resources.ts", "bins/src/bin/resources/mod.rs"].map(|file| Path::new(FOLDER).join(file));
    assert_eq!(found, [Err((ErrorKind::Other, broken)), Err((ErrorKind::InvalidInput, refused)), Ok(whole.clone()), Ok(whole), Ok(bins.clone()), Ok(bins)]);

    let files = located.iter().filter_map(|(app, reader)| Some((*app, [(&reader.as_ref().ok()?.path, String::new())])));
    let refused = source_tree(&root, &document).write(files).await.err().map_or_else(Vec::new, |WriteError(errors)| errors.into());
    let refused = refused.iter().map(|error| error.app.as_ref().map(AsRef::as_ref)).collect_vec();
    assert_eq!(refused, [Some("second"), Some("alias")], "the later app of each file");
    Ok(())
}

// --- [LINKS]

#[tokio::test]
async fn a_folder_above_a_linked_app_is_found_behind_the_link() -> Result<(), Failure> {
    let (_temp, root) =
        tree(&[("../../services/api/pyproject.toml", "[project]\nname = \"api\"\n\n[tool.uv.build-backend]\nmodule-root = \"../shared/src\""), ("../../services/shared/src/api/__init__.py", "")])?;
    fs_err::os::unix::fs::symlink("../services/api", root.join("apps/api"))?;
    let document = compiled([app("api", python("apps/api"))])?;
    let files = build_tree(&root, &document).locate(&document.apps).await?;
    assert_matches!(files.as_slice(), [(_, Ok(Reader { path, .. }))] if path == Path::new("services/shared/src/api/app_resources/__init__.py"));
    Ok(())
}

#[tokio::test]
async fn an_app_that_a_link_leads_out_of_the_tree_is_refused() -> Result<(), Failure> {
    let ((_temp, root), (_outside, elsewhere)) = (tree(&[])?, tree(&[("main.py", "")])?);
    fs_err::os::unix::fs::symlink(elsewhere.join(FOLDER), root.join("apps/linked"))?;
    let document = compiled([app("linked", python("apps/linked"))])?;
    let located = build_tree(&root, &document).locate(&document.apps).await?;
    assert_matches!(located.as_slice(), [(_, Err(refused))] if refused.reason.contains("outside the source tree"));
    Ok(())
}

#[tokio::test]
async fn a_build_from_another_tree_reads_projects_there_and_served_folders_in_the_checkout() -> Result<(), Failure> {
    let ((_temp, root), (_archive, build)) = (tree(&[("public/index.html", "")])?, tree(&[("Cargo.toml", cargo!("")), ("src/lib.rs", "")])?);
    let document = compiled([app("built", rust(FOLDER)), app("served", files(format!("{FOLDER}/public")))])?;
    let located = SourceTree { build_root: Some(&build), ..source_tree(&root, &document) }.locate(&document.apps).await?;
    let paths = located.into_iter().map(|(_, reader)| reader.map(|reader| reader.path)).collect::<Result<Vec<_>, _>>()?;
    assert_eq!(paths, ["src/resources/mod.rs", "public/zirbana/resources.ts"].map(|path| Path::new(FOLDER).join(path)));
    Ok(())
}

// --- [WRITING]

#[tokio::test]
async fn a_run_leaves_the_files_it_writes_and_takes_away_what_none_of_them_needs() -> Result<(), Failure> {
    const FILES: [&str; 4] = ["zirbana/clients/stock.ts", "zirbana/clients/v1/stock_pb.ts", "zirbana/messages.ts", "zirbana/resources.ts"];
    let document = compiled([portfolio(&[])])?;
    let write = async |root: &Path, paths: &[&str]| {
        let document = Document { apps: document.apps.iter().take(paths.len()).cloned().collect(), ..document.clone() };
        source_tree(root, &document).write(document.apps.iter().map(|app| (app, paths.iter().map(|path| (*path, String::new()))))).await
    };
    let histories = FILES.into_iter().powerset().filter(|former| former.contains(&FILES[3])).cartesian_product(FILES.into_iter().powerset());
    for (former, present) in histories {
        let (_temp, root) = tree(&[])?;
        let root = root.join(FOLDER);
        write(&root, &former).await?;
        let written = write(&root, &present).await?;
        let within = |paths: &[&str]| paths.iter().map(|path| root.join(path)).collect_vec();
        let removed = former.iter().copied().filter(|path| !present.contains(path)).collect_vec();
        assert_eq!(written, Written { files: within(&present), removed: within(&removed), kept: Vec::new(), .. }, "{former:?}, then {present:?}");

        let entries = WalkDir::new(&root).min_depth(1).into_iter().filter_entry(|entry| entry.file_name() != ".zirbana");
        let found = entries.map_ok(DirEntry::into_path).collect::<Result<BTreeSet<_>, _>>().map_err(io::Error::from)?;
        let rules = present.first().map(|_| Path::new("zirbana/.gitignore"));
        let wanted = rules.into_iter().chain(present.iter().flat_map(|path| Path::new(path).ancestors())).filter(|path| *path != Path::new("")).map(|path| root.join(path));
        assert_eq!(found, wanted.collect(), "{former:?}, then {present:?}");
    }
    Ok(())
}

#[rstest]
#[tokio::test]
async fn a_reader_that_no_record_names_is_replaced(
    #[values(Language::TypeScript, Language::JavaScript, Language::Python, Language::CSharp, Language::Rust)] language: Language,
) -> Result<(), Failure> {
    let (project, backend, reader) = (Project::new(language, [])?, backend("studio").apps(application("shop", language)), reader(language, Library::Embedded, &[]));
    project.generate(&reader, &backend, &[]).await?;
    let document = document(&backend)?;
    let (app, beside) = (consumer(&document)?, reader.path.with_file_name("added"));
    let files = [&reader.path, &beside].map(|path| (path, "next".to_owned()));
    project.tree(&document).write([(app, files)]).await?;
    assert_eq!(fs_err::read_to_string(project.path(".").join(reader.path))?, "next");
    Ok(())
}

#[rstest]
#[case::by_a_file_that_quotes_our_heading("desk/resources.ts", "import a from 'a';\n\nconst text = 'written by `zirbana generate`';\n")]
#[case::by_rules("desk/.gitignore", "*.tmp\n")]
#[tokio::test]
async fn a_run_names_every_folder_that_the_team_or_another_app_holds_and_changes_no_file(#[case] path: &str, #[case] text: &str) -> Result<(), Failure> {
    let (_temp, root) = tree(&[(path, text), ("shop/notes.txt", ""), ("web/__pycache__/resources.pyc", "")])?;
    let (root, document) = (root.join(FOLDER), compiled(["web", "shop", "desk", "alias"].map(|name| app(name, node(name))))?);
    fs_err::os::unix::fs::symlink("web", root.join("alias"))?;
    let files = document.apps.iter().map(|app| (app, [(format!("{}/resources.ts", app.id.name()), String::new())]));
    let refused = source_tree(&root, &document).write(files).await.err().map_or_else(Vec::new, |WriteError(errors)| errors.into());
    let refused = refused.iter().map(|error| error.app.as_ref().map(AsRef::as_ref)).collect_vec();
    assert_eq!(refused, [Some("alias"), Some("desk"), Some("shop")]);
    assert_eq!((fs_err::read_to_string(root.join(path))?.as_str(), fs_err::exists(root.join("web/resources.ts"))?), (text, false));
    Ok(())
}

#[tokio::test]
async fn a_record_that_cannot_be_read_is_named() -> Result<(), Failure> {
    let ((_temp, root), document) = (tree(&[("../../.zirbana/generated.json", "{")])?, compiled([portfolio(&[])])?);
    let refused = source_tree(&root, &document).write(document.apps.iter().map(|app| (app, [("zirbana/resources.ts", String::new())]))).await;
    assert_matches!(refused, Err(WriteError(errors)) if errors.first().path == Path::new(".zirbana/generated.json") && errors.first().kind == ErrorKind::InvalidData);
    Ok(())
}

#[tokio::test]
async fn a_second_run_repairs_an_edited_file_alone() -> Result<(), Failure> {
    let ((_temp, root), document) = (tree(&[])?, compiled(["desk", "shop"].map(|name| app(name, node(name))))?);
    let write = async || {
        let files = document.apps.iter().map(|app| (app, [(format!("{}/resources.ts", app.id.name()), "written".to_owned())]));
        source_tree(&root, &document).write(files).await
    };
    let written = write().await?;
    let [edited, beside, rules] = ["desk/resources.ts", "shop/resources.ts", "desk/.gitignore"].map(|file| root.join(file));
    fs_err::remove_file(&rules)?;
    fs_err::write(&edited, "edited")?;
    fs_err::File::open(&beside)?.into_file().set_modified(SystemTime::UNIX_EPOCH)?;
    assert_eq!(write().await?, written);
    let left = (fs_err::exists(rules)?, fs_err::read_to_string(edited)?, fs_err::metadata(beside)?.modified()?);
    assert_eq!(left, (false, "written".to_owned(), SystemTime::UNIX_EPOCH), "rules the team removed, the edited file and the one beside it");
    Ok(())
}

#[rstest]
#[case::beside_compiled_code("__pycache__/resources.pyc", &["resources.ts"], &[], None)]
#[case::beside_a_file_of_the_team("helper.ts", &["resources.ts"], &[""], Some(["helper.ts"].as_slice()))]
#[case::that_the_team_changed("resources.ts", &[], &["resources.ts"], Some([".gitignore", "resources.ts"].as_slice()))]
#[tokio::test]
async fn a_file_no_app_needs_goes_and_what_the_team_wrote_stays(
    #[case] edited: &str,
    #[case] removed: &[&str],
    #[case] kept: &[&str],
    #[case] left: Option<&[&str]>,
    #[values(Fate::Removed, Fate::Moved, Fate::Image)] fate: Fate,
) -> Result<(), Failure> {
    let ((_temp, root), former) = (tree(&[])?, compiled([portfolio(&[])])?);
    let (folder, owner) = (root.join("former"), former.apps.first().ok_or_else(|| Failure::Unplaced { project: root.clone() })?);
    source_tree(&root, &former).write([(owner, [("former/resources.ts", String::new())])]).await?;
    write(&folder, [(edited, "changed")])?;
    let (present, file) = match fate {
        Fate::Removed => (Document { apps: Vec::new(), ..former.clone() }, None),
        Fate::Moved => (former.clone(), Some((owner, [("present/resources.ts", String::new())]))),
        Fate::Image => (compiled([app("portfolio", image(format!("ghcr.io/acme/portfolio@sha256:{}", "0".repeat(64))))])?, None),
    };
    let tree = source_tree(&root, &present);
    let within = |paths: &[&str]| paths.iter().map(|path| if path.is_empty() { folder.clone() } else { folder.join(path) }).collect_vec();
    let files = file.iter().flat_map(|(_, files)| files).map(|(path, _)| root.join(path)).collect();
    assert_eq!(tree.write(file.clone()).await?, Written { files, removed: within(removed), kept: within(kept), .. });
    let names = fs_err::read_dir(&folder).ok().map(|entries| entries.map_ok(|entry| entry.file_name()).collect::<io::Result<BTreeSet<_>>>()).transpose()?;
    assert_eq!(names, left.map(|names| names.iter().map(Into::into).collect()));
    let again = tree.write(file).await?;
    assert_eq!((again.removed, again.kept), (Vec::new(), Vec::new()), "a path is forgotten once it is settled");
    Ok(())
}

#[tokio::test]
async fn a_moved_app_keeps_its_file_when_its_former_folder_links_to_the_new_one() -> Result<(), Failure> {
    let ((_temp, root), document) = (tree(&[])?, compiled([portfolio(&[])])?);
    let write = async |path: &str| source_tree(&root, &document).write(document.apps.iter().map(|app| (app, [(path, String::new())]))).await;
    write("former/resources.ts").await?;
    fs_err::rename(root.join("former"), root.join("present"))?;
    fs_err::os::unix::fs::symlink("present", root.join("former"))?;
    let file = root.join("present/resources.ts");
    assert_eq!((write("present/resources.ts").await?, fs_err::exists(&file)?), (Written { files: vec![file], removed: Vec::new(), kept: Vec::new(), .. }, true));
    Ok(())
}

#[tokio::test]
async fn runs_that_write_new_files_at_once_all_succeed_and_leave_each_whole() -> Result<(), Failure> {
    let ((_temp, root), text) = (tree(&[])?, "whole ".repeat(2_000));
    let document = compiled(array::from_fn::<_, 32, _>(|index| app(format!("app-{index}"), node(format!("app-{index}")))))?;
    let (tree, emptied) = (source_tree(&root, &document), Document { apps: Vec::new(), ..document.clone() });
    let file = |app: &zirbana::App| format!("{}/resources.ts", app.id.name());
    let runs = (0..4).flat_map(|_| &document.apps).map(|app| tree.write([(app, [(file(app), text.clone())])]));
    let refused = join_all(runs).await.into_iter().filter_map(Result::err).map(|refused| refused.to_string()).collect::<Vec<_>>();
    let torn = document.apps.iter().map(file).filter(|file| fs_err::read_to_string(root.join(file)).ok().as_ref() != Some(&text)).collect::<Vec<_>>();
    assert_eq!((refused, torn), (Vec::new(), Vec::new()));
    let last = source_tree(&root, &emptied).write(iter::empty::<(_, [(&str, String); 1])>()).await?;
    let recorded = last.removed.into_iter().collect::<BTreeSet<_>>();
    assert_eq!(recorded, document.apps.iter().map(|app| root.join(file(app))).collect(), "files that runs at once recorded");
    Ok(())
}
