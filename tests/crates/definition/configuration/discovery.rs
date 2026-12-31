use core::{assert_matches, iter, slice};
use std::fs::Permissions;
use std::os::unix::fs::PermissionsExt;
use std::path::{Path, PathBuf};
use std::process::Command;
use std::time::SystemTime;
use std::{collections::BTreeSet, ffi::OsStr, io};

use futures::future::join_all;
use nonempty_collections::{IntoNonEmptyIterator, NEVec, NonEmptyIterator};
use rstest::rstest;
use serde_json::{Value, json};
use tempfile::TempDir;
use zirbana::{app::App, names::Name};
use zirbana_configuration::{Inputs, Language, Library, ProjectError, Reader, SourceTree, Toolchain, Written};

use super::{Failure, ROOT, document, run_command, write_files};

// --- [FIXTURES] ------------------------------------------------------------------------

const FOLDER: &str = "apps/portfolio";
const WRITTEN: &str = "// Resources of app `portfolio`, written by `zirbana generate`.\n";

macro_rules! csproj {
    ($frameworks:literal, $more:literal) => {
        concat!(r#"<Project Sdk="Microsoft.NET.Sdk"><PropertyGroup><TargetFrameworks>"#, $frameworks, "</TargetFrameworks></PropertyGroup>", $more, "</Project>")
    };
}

macro_rules! cargo {
    ($more:literal) => {
        concat!("[workspace]\n\n[package]\nname = \"portfolio\"\nversion = \"0.1.0\"\nedition = \"2024\"\n", $more)
    };
}

macro_rules! package {
    ($dependencies:literal) => {
        concat!("[[package]]\nname = \"company-records\"\nversion = \"1.0.0\"\n", $dependencies, "\n")
    };
}

fn tree(files: &[(&str, &str)]) -> io::Result<(TempDir, PathBuf)> {
    let temp = TempDir::new()?;
    let root = fs_err::canonicalize(temp.path())?;
    let folder = root.join(FOLDER);
    fs_err::create_dir_all(&folder)?;
    files.iter().try_for_each(|(path, text)| {
        let file = folder.join(path);
        fs_err::create_dir_all(file.with_file_name(""))?;
        fs_err::write(file, text)
    })?;
    Ok((temp, root))
}

fn source_tree(root: &Path) -> SourceTree<'_> { SourceTree { root, toolchain: Toolchain { compiler_root: Some(Path::new(ROOT)), .. }, .. } }

fn beside<'file>(project: (&'file str, &'file str), files: &[&'file str]) -> Vec<(&'file str, &'file str)> { iter::once(project).chain(files.iter().map(|file| (*file, ""))).collect() }

fn first(refusals: NEVec<(Option<Name>, ProjectError)>) -> ProjectError { refusals.into_nonempty_iter().next().0.1 }

fn app(name: &str, source: &Value) -> Result<App, Failure> { Ok(serde_path_to_error::deserialize(json!({ "id": format!("app:{name}"), "source": source }))?) }

fn source(project: &str) -> Value {
    match project {
        "pyproject.toml" => json!({ "python": { "path": FOLDER } }),
        "Cargo.toml" => json!({ "rust": { "path": FOLDER } }),
        "Api.csproj" => json!({ "dotnet": { "path": format!("{FOLDER}/{project}") } }),
        _ => json!({ "node": { "path": FOLDER } }),
    }
}

async fn located(files: &[(&str, &str)], source: &Value) -> Result<Reader, Failure> {
    let (_temp, root) = tree(files)?;
    let app = app("portfolio", source)?;
    let file = source_tree(&root).locate([&app], |_, _| None).await?.pop().map(|(_, file)| file).transpose()?;
    file.ok_or(Failure::Unplaced { project: root })
}

// --- [TESTS] ---------------------------------------------------------------------------

// --- [LANGUAGES]

#[rstest]
#[case::folder_an_inherited_config_includes_before_it_exists(
    &[("tsconfig.json", r#"{ "extends": "../../tsconfig.base.json" }"#), ("../../tsconfig.base.json", r#"{ "include": ["${configDir}/src", "${configDir}/tests"] }"#)],
    "src/zirbana/resources.ts", Some("tsconfig.json")
)]
#[case::folder_a_stricter_build_shares(
    &[("tsconfig.json", "{}"), ("tsconfig.build.json", r#"{ "compilerOptions": { "rootDir": "src" }, "include": ["src"] }"#)],
    "src/zirbana/resources.ts", Some("tsconfig.build.json")
)]
#[case::variant_for_the_app_beside_one_for_tooling(
    &[
        ("tsconfig.json", r#"{ "files": [] }"#),
        ("tsconfig.app.json", r#"{ "include": ["src"] }"#),
        ("tsconfig.node.json", r#"{ "include": ["config/*.ts"] }"#),
        ("config/setup.ts", ""),
    ],
    "src/zirbana/resources.ts", Some("tsconfig.app.json")
)]
#[case::referenced_leaf_project(
    &[
        ("tsconfig.json", r#"{ "files": [], "references": [{ "path": "./worker" }] }"#),
        ("worker/tsconfig.json", r#"{ "compilerOptions": { "composite": true }, "include": ["src"] }"#),
    ],
    "worker/src/zirbana/resources.ts", Some("worker/tsconfig.json")
)]
#[case::app_before_the_package_it_references(
    &[
        ("tsconfig.json", r#"{ "compilerOptions": { "rootDir": "src" }, "references": [{ "path": "../../packages/ui" }] }"#),
        ("../../packages/ui/tsconfig.json", r#"{ "compilerOptions": { "composite": true } }"#),
        ("../../packages/ui/button.ts", ""),
    ],
    "src/zirbana/resources.ts", Some("tsconfig.json")
)]
#[case::folder_that_two_composite_projects_share(
    &[
        ("tsconfig.server.json", r#"{ "compilerOptions": { "composite": true }, "include": ["server", "shared"] }"#),
        ("tsconfig.worker.json", r#"{ "compilerOptions": { "composite": true }, "include": ["shared", "worker"] }"#),
    ],
    "shared/zirbana/resources.ts", Some("tsconfig.server.json")
)]
#[case::entry_file_that_cannot_import_it_yet(&[("tsconfig.worker.json", r#"{ "files": ["worker/main.ts"] }"#), ("worker/main.ts", "")], "worker/zirbana/resources.ts", None)]
#[case::folder_a_workspace_project_includes(&[("../../tsconfig.json", r#"{ "include": ["apps/*/src"] }"#), ("src/main.ts", "")], "src/zirbana/resources.ts", Some("../../tsconfig.json"))]
#[case::workspace_project_that_leaves_the_app_out(&[("../../tsconfig.json", r#"{ "include": ["packages/*/src"] }"#), ("main.ts", "")], "zirbana/resources.ts", None)]
#[case::project_of_javascript_alone(&[("jsconfig.json", r#"{ "include": ["lib"] }"#)], "lib/zirbana/resources.ts", Some("jsconfig.json"))]
#[tokio::test]
async fn a_node_app_finds_its_file_where_its_project_compiles_it(#[case] files: &[(&str, &str)], #[case] want: &str, #[case] config: Option<&str>) -> Result<(), Failure> {
    let ((_temp, root), app) = (tree(files)?, app("portfolio", &source("tsconfig.json"))?);
    let reader = source_tree(&root).locate([&app], |_, _| None).await?.pop().map(|(_, file)| file).transpose()?.ok_or_else(|| Failure::Unplaced { project: root.clone() })?;
    assert_eq!(reader.path, Path::new(FOLDER).join(want), "{files:?}");
    write_files(&root, reader.render(&document(slice::from_ref(&app)), &app, Inputs { .. }).map_err(|refusals| Failure::Refused(refusals.into()))?)?;
    let path = root.join(reader.path);
    config.map_or(Ok(()), |config| {
        let mut compiler = Command::new(Path::new(ROOT).join("node_modules/.bin/tsc"));
        let printed = run_command(compiler.current_dir(root.join(FOLDER)).args(["--noEmit", "--target", "esnext", "--module", "nodenext", "--listFiles", "--pretty", "false", "-p", config]))?;
        assert!(printed.lines().any(|file| Path::new(file) == path), "{config} omitted {} from its source files", path.display());
        Ok(())
    })
}

#[rstest]
#[case::compiler_that_writes_javascript("{}", false)]
#[case::compiler_that_only_checks(r#"{ "compilerOptions": { "noEmit": true, "allowImportingTsExtensions": true } }"#, true)]
#[case::compiler_that_rewrites_imports(r#"{ "compilerOptions": { "rewriteRelativeImportExtensions": true } }"#, true)]
#[tokio::test]
async fn generated_modules_import_each_other_as_the_compiler_of_the_app_allows(#[case] config: &str, #[case] is_source: bool) -> Result<(), Failure> {
    let reader = located(&[("tsconfig.json", config), ("package.json", r#"{ "dependencies": { "postgres": "4" } }"#)], &source("tsconfig.json")).await?;
    assert_eq!(["allowImportingTsExtensions", "postgres"].map(|feature| reader.features.contains(feature)), [is_source, true]);
    Ok(())
}

#[rstest]
#[case::checks_without_the_option("jsconfig.json", r#"{ "compilerOptions": { "checkJs": true } }"#, false, Some("apps/portfolio/jsconfig.json"))]
#[case::checks_that_a_folder_above_states("../../jsconfig.json", r#"{ "compilerOptions": { "checkJs": true }, "include": ["apps"] }"#, false, Some("jsconfig.json"))]
#[case::checks_above_that_leave_the_app_out("../../jsconfig.json", r#"{ "compilerOptions": { "checkJs": true }, "include": ["packages"] }"#, false, None)]
#[case::checks_with_the_option("jsconfig.json", r#"{ "compilerOptions": { "checkJs": true, "allowImportingTsExtensions": true } }"#, false, None)]
#[case::scripts_nobody_checks("jsconfig.json", "{}", false, None)]
#[case::site_whose_reader_is_a_script("jsconfig.json", r#"{ "compilerOptions": { "checkJs": true } }"#, true, None)]
#[tokio::test]
async fn a_javascript_project_is_named_when_it_refuses_the_files_it_has_to_import(#[case] config: &str, #[case] text: &str, #[case] is_site: bool, #[case] want: Option<&str>) -> Result<(), Failure> {
    let node = source("jsconfig.json");
    let source = if is_site { json!({ "files": { "folder": "dist", "from": node } }) } else { node };
    let reader = located(&[(config, text), ("main.js", "")], &source).await?;
    assert_eq!((reader.language, reader.features.contains("allowImportingTsExtensions"), reader.incomplete_config.as_deref()), (Language::JavaScript, true, want.map(Path::new)), "{text}");
    Ok(())
}

#[rstest]
#[case::source_folder_before_a_flat_package("[project]\nname = \"My.App--Name\"", &["my_app_name/__init__.py", "src/my_app_name/__init__.py", "main.py"], "src/my_app_name")]
#[case::installed_package_nobody_wrote_yet("[build-system]\nbuild-backend = \"hatchling.build\"\n\n[project]\nname = \"my-api\"", &[], "src/my_api")]
#[case::uv_namespace(
    "[project]\nname = \"api\"\n\n[tool.uv.build-backend]\nmodule-root = \"lib\"\nmodule-name = \"company.service\"",
    &["src/api/__init__.py", "lib/company/service/__init__.py"], "lib/company/service"
)]
#[case::uv_modules_of_one_wheel("[project]\nname = \"api\"\n\n[tool.uv.build-backend]\nmodule-name = [\"api\", \"jobs\"]", &["src/jobs/__init__.py"], "src/jobs")]
#[case::poetry_package_that_reaches_the_wheel(
    "[tool.poetry]\nname = \"api\"\npackages = [{ include = \"legacy\", format = \"sdist\" }, { include = \"core\", from = \"lib\", format = [\"sdist\", \"wheel\"] }]",
    &["legacy/__init__.py", "lib/core/__init__.py"], "lib/core"
)]
#[case::hatchling_wheel_before_its_build_defaults(
    "[project]\nname = \"api\"\n\n[tool.hatch.build]\npackages = [\"lib/core\"]\n\n[tool.hatch.build.targets.wheel]\npackages = [\"src/service\"]",
    &["src/api/__init__.py", "lib/core/__init__.py", "src/service/__init__.py"], "src/service"
)]
#[case::package_only_the_backend_knows(
    "[build-system]\nbuild-backend = \"maturin\"\n\n[project]\nname = \"my-api\"\n\n[tool.maturin]\npython-source = \"python\"",
    &["python/geo/__init__.py", "tests/__init__.py"], "python/geo"
)]
#[case::scripts_in_a_source_folder("[project]\nname = \"desk\"", &["src/main.py", "setup.py"], "src")]
#[case::poetry_project_that_states_no_mode("[tool.poetry]\nname = \"my-api\"", &[], "src/my_api")]
#[case::project_uv_leaves_uninstalled("[build-system]\n\n[project]\nname = \"desk\"\n\n[tool.poetry]\n\n[tool.uv]\npackage = false", &["main.py"], "")]
#[tokio::test]
async fn a_python_app_finds_its_package_beside_the_code_that_imports_it(#[case] project: &str, #[case] files: &[&str], #[case] want: &str) -> Result<(), Failure> {
    let file = located(&beside(("pyproject.toml", project), files), &source("pyproject.toml")).await?;
    assert_eq!(file.path, Path::new(FOLDER).join(want).join("app_resources/__init__.py"), "{project}");
    Ok(())
}

#[tokio::test]
async fn a_python_folder_without_a_project_file_takes_the_resources_beside_its_scripts() -> Result<(), Failure> {
    assert_eq!(located(&[("main.py", "")], &source("pyproject.toml")).await?.path, Path::new("apps/portfolio/app_resources/__init__.py"));
    Ok(())
}

#[rstest]
#[case::default_binary(cargo!("default-run = \"import\"\n"), &["src/main.rs", "src/bin/import.rs"], None, "src/bin")]
#[case::library_before_binaries(cargo!("[lib]\npath = \"src/core/lib.rs\"\n"), &["src/main.rs", "src/core/lib.rs"], None, "src/core")]
#[case::library_for_other_languages(cargo!("[lib]\ncrate-type = [\"cdylib\"]\n"), &["src/lib.rs"], None, "src")]
#[case::binary_beside_a_library_it_cannot_link(cargo!("[lib]\ncrate-type = [\"cdylib\"]\n"), &["src/lib.rs", "src/bin/import.rs"], None, "src/bin")]
#[case::named_binary_before_the_default(cargo!("default-run = \"portfolio\"\n"), &["src/main.rs", "src/lib.rs", "src/bin/import.rs"], Some("import"), "src/bin")]
#[tokio::test]
async fn a_rust_app_finds_its_module_beside_the_crate_it_runs(#[case] manifest: &str, #[case] files: &[&str], #[case] bin: Option<&str>, #[case] want: &str) -> Result<(), Failure> {
    let file = located(&beside(("Cargo.toml", manifest), files), &json!({ "rust": { "path": FOLDER, "bin": bin } })).await?;
    assert_eq!(file.path, Path::new(FOLDER).join(want).join("resources/mod.rs"), "{manifest}");
    Ok(())
}

// --- [LIBRARIES]

#[rstest]
#[case::cargo_dependency("Cargo.toml", cargo!("[dependencies]\nzirbana-resources = \"1\""), Library::Referenced)]
#[case::cargo_dependency_the_app_does_not_always_have(
    "Cargo.toml",
    cargo!("[dependencies]\nzirbana-resources = { version = \"1\", optional = true }\n[target.'cfg(windows)'.dependencies]\nzirbana-resources = \"1\"\n[dev-dependencies]\nzirbana-resources = \"1\""),
    Library::Embedded
)]
#[case::cargo_dependency_under_another_name("Cargo.toml", cargo!("[dependencies]\nshared = { package = \"zirbana-resources\", version = \"1\" }"), Library::Embedded)]
#[case::csharp_project_of_one_framework(
    "Api.csproj",
    csproj!("", r#"<PropertyGroup><TargetFramework>net11.0</TargetFramework></PropertyGroup><ItemGroup><ProjectReference Include="../Zirbana/Zirbana.csproj" /></ItemGroup>"#),
    Library::Referenced
)]
#[case::csharp_engine_which_brings_it(
    "Api.csproj",
    csproj!("net10.0;net11.0", r#"<ItemGroup><PackageReference Include="Zirbana.Engine" Version="1.0.0" /></ItemGroup>"#),
    Library::Referenced
)]
#[case::nuget_package_of_one_framework(
    "Api.csproj",
    csproj!("net10.0;net11.0", r#"<ItemGroup Condition="'$(TargetFramework)' == 'net11.0'"><PackageReference Include="Zirbana" Version="1.0.0" /></ItemGroup>"#),
    Library::Embedded
)]
#[case::npm_dependency("package.json", r#"{ "dependencies": { "zirbana": "workspace:*" } }"#, Library::Referenced)]
#[case::npm_library_whose_app_brings_it("package.json", r#"{ "peerDependencies": { "zirbana": "^1" } }"#, Library::Referenced)]
#[case::npm_dependency_that_stays_out_of_production("package.json", r#"{ "devDependencies": { "zirbana": "^1" }, "optionalDependencies": { "zirbana": "^1" } }"#, Library::Embedded)]
#[case::npm_dependency_of_the_workspace("../../package.json", r#"{ "dependencies": { "zirbana": "^1" } }"#, Library::Referenced)]
#[case::python_dependency("pyproject.toml", "[project]\nname = \"desk\"\ndependencies = [\"httpx\", \"Zirbana[jobs]>=1\"]", Library::Referenced)]
#[case::python_dependency_of_one_platform("pyproject.toml", "[project]\nname = \"desk\"\ndependencies = [\"zirbana; sys_platform == 'linux'\"]", Library::Embedded)]
#[case::python_dependency_of_a_group("pyproject.toml", "[project]\nname = \"desk\"\ndependencies = [\"zirbana-tools\"]\n\n[dependency-groups]\ndev = [\"zirbana\"]", Library::Embedded)]
#[case::poetry_dependency("pyproject.toml", "[tool.poetry]\nname = \"desk\"\n\n[tool.poetry.dependencies]\nzirbana = { version = \"^1\", extras = [\"jobs\"] }", Library::Referenced)]
#[case::poetry_dependency_of_an_extra("pyproject.toml", "[tool.poetry]\nname = \"desk\"\n\n[tool.poetry.dependencies]\nzirbana = { version = \"^1\", optional = true }", Library::Embedded)]
#[case::pip_requirement("requirements.txt", "# pinned\nhttpx==1.0\nzirbana==1.0.0 --hash=sha256:00\n", Library::Referenced)]
#[tokio::test]
async fn an_app_shares_the_connection_types_it_can_always_import(#[case] project: &str, #[case] text: &str, #[case] want: Library) -> Result<(), Failure> {
    let stated = if project == "requirements.txt" { "pyproject.toml" } else { project };
    let reader = located(&[(project, text), ("src/main.rs", "")], &source(stated)).await?;
    assert_eq!(reader.library, want, "{text}");
    Ok(())
}

#[rstest]
#[case::passed_on("", Library::Referenced)]
#[case::kept_to_itself(r#" PrivateAssets="all""#, Library::Embedded)]
#[tokio::test]
async fn a_csharp_app_shares_the_types_that_its_library_passes_on(#[case] assets: &str, #[case] want: Library) -> Result<(), Failure> {
    let project =
        |reference: &str| format!(r#"<Project Sdk="Microsoft.NET.Sdk"><PropertyGroup><TargetFramework>net11.0</TargetFramework></PropertyGroup><ItemGroup>{reference}</ItemGroup></Project>"#);
    let library = project(&format!(r#"<PackageReference Include="Zirbana" Version="1.0.0"{assets} />"#));
    let files = [("Api.csproj", project(r#"<ProjectReference Include="../orders/Orders.csproj" />"#)), ("../orders/Orders.csproj", library)];
    let reader = located(&files.each_ref().map(|(path, text)| (*path, text.as_str())), &source("Api.csproj")).await?;
    assert_eq!(reader.library, want);
    Ok(())
}

#[rstest]
#[case::brought_by_a_package("lib/net10.0/Zirbana.dll", Library::Referenced)]
#[case::kept_out_of_compilation("lib/net10.0/_._", Library::Embedded)]
#[tokio::test]
async fn a_restored_csharp_app_shares_the_types_nuget_compiles_it_with(#[case] assembly: &str, #[case] want: Library) -> Result<(), Failure> {
    let project = csproj!("net11.0", r#"<ItemGroup><PackageReference Include="Company.Records" Version="1.0.0" /></ItemGroup>"#);
    let restored = json!({ "version": 4, "targets": { "net11.0": { "Zirbana/1.0.0": { "type": "package", "compile": { assembly: {} } } } } }).to_string();
    let reader = located(&[("Api.csproj", project), ("obj/project.assets.json", &restored)], &source("Api.csproj")).await?;
    assert_eq!(reader.library, want);
    Ok(())
}

#[rstest]
#[case::locked_for_a_workspace("../../uv.lock", package!("dependencies = [{ name = \"zirbana\" }]"), Library::Referenced)]
#[case::locked_for_one_platform("../../uv.lock", package!("dependencies = [{ name = \"zirbana\", marker = \"sys_platform == 'linux'\" }]"), Library::Embedded)]
#[case::locked_by_poetry("poetry.lock", package!("[package.dependencies]\nzirbana = \"^1\""), Library::Referenced)]
#[case::locked_for_every_installer("pylock.toml", "[[packages]]\nname = \"company-records\"\n\n[[packages]]\nname = \"zirbana\"\n", Library::Referenced)]
#[case::locked_for_every_installer_on_one_platform("pylock.toml", "[[packages]]\nname = \"zirbana\"\nmarker = \"sys_platform == 'linux'\"\n", Library::Embedded)]
#[case::pinned_with_all_it_brings("requirements.txt", "company-records==1.0.0 --hash=sha256:00\nzirbana==1.0.0 --hash=sha256:00\n", Library::Referenced)]
#[tokio::test]
async fn a_python_app_shares_the_records_that_its_library_brings(#[case] lock: &str, #[case] locked: &str, #[case] want: Library) -> Result<(), Failure> {
    let project = ("pyproject.toml", "[project]\nname = \"desk\"\ndependencies = [\"Company_Records>=1\"]");
    let reader = located(&[project, (lock, locked)], &source("pyproject.toml")).await?;
    assert_eq!(reader.library, want, "{locked}");
    Ok(())
}

#[rstest]
#[case::without_a_lockfile(&[], Library::Referenced, &["httpx2", "zirbana"])]
#[case::beside_a_lockfile(&[("uv.lock", package!(""))], Library::Embedded, &[])]
#[case::below_the_lockfile_of_a_workspace(&[("../../uv.lock", package!(""))], Library::Referenced, &["httpx2", "zirbana"])]
#[tokio::test]
async fn a_python_app_and_its_clients_count_on_requirements_only_where_a_build_installs_them(
    #[case] lockfiles: &[(&str, &str)],
    #[case] library: Library,
    #[case] features: &[&str],
) -> Result<(), Failure> {
    let project = [("pyproject.toml", "[project]\nname = \"desk\""), ("requirements.txt", "httpx2==1.0.0 --hash=sha256:00\nzirbana==1.0.0 --hash=sha256:00\n")];
    let reader = located(&[project.as_slice(), lockfiles].concat(), &source("pyproject.toml")).await?;
    assert_eq!((reader.library, reader.features), (library, features.iter().map(|&feature| feature.to_owned()).collect()), "{lockfiles:?}");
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
    let app = app("portfolio", &json!({ "dotnet": { "path": path, "secrets": { "NuGetPackageSourceCredentials_feed": { "secret": {} } } } }))?;
    let tree = SourceTree { root: &root, toolchain: Toolchain { path: Some(folder.as_os_str()), .. }, .. };
    let diagnostic = async |user: &str, password: &str| {
        let feed = format!("Username={user};Password={password}");
        let result = tree.locate([&app], |_, _| Some(&feed)).await?;
        fs_err::remove_file(folder.join(password))?;
        match result.into_iter().next() {
            Some((_, Err(ProjectError::Refused { project, reason }))) if project == path => Ok((None, reason)),
            Some((_, Err(ProjectError::Unavailable { project, tool, reason }))) if project == path => Ok((Some(tool), reason)),
            Some((_, Err(error))) => Err(Failure::Placed(error)),
            _ => Err(Failure::Unplaced { project: path.clone() }),
        }
    };
    assert_eq!(diagnostic("alice", "first").await?, diagnostic("bob", "second").await?);
    Ok(())
}

#[rstest]
#[case::circular_base(&[("tsconfig.json", r#"{ "extends": "./a.json" }"#), ("a.json", r#"{ "extends": "./tsconfig.json" }"#)], &["Circular"])]
#[case::source_root_elsewhere(&[("tsconfig.json", r#"{ "compilerOptions": { "rootDir": "../../outside" } }"#)], &["`outside`", "`apps/portfolio/zirbana/resources.ts`"])]
#[case::manifest_of_another_form(&[("package.json", r#"{ "dependencies": ["zirbana"] }"#)], &["package manifest"])]
#[case::setting_of_another_type(&[("pyproject.toml", "[tool.uv.build-backend]\nmodule-root = 3")], &["`tool.uv.build-backend.module-root`", "string"])]
#[case::installed_scripts_without_a_package(&[("pyproject.toml", "[build-system]\n\n[project]\nname = \"desk\""), ("main.py", "")], &["no package", "`tool.uv.package = false`"])]
#[case::scripts_that_poetry_would_install_without_a_package(&[("pyproject.toml", "[tool.poetry]\nname = \"desk\""), ("main.py", "")], &["no package", "`tool.poetry.package-mode = false`"])]
#[case::wheel_that_would_leave_the_file_out(
    &[("pyproject.toml", "[build-system]\n\n[tool.setuptools]\npackages = [\"desk\"]"), ("desk/__init__.py", "")],
    &["`desk.app_resources`", "`tool.setuptools.packages`"]
)]
#[case::several_binaries(&[("Cargo.toml", cargo!("")), ("src/main.rs", ""), ("src/bin/import.rs", "")], &["`bin`", "portfolio", "import"])]
#[case::compile_item_one_framework_removes(
    &[("Api.csproj", csproj!("net10.0;net11.0", r#"<ItemGroup Condition="'$(TargetFramework)' == 'net10.0'"><Compile Remove="zirbana/Zirbana.g.cs" /></ItemGroup>"#))],
    &["apps/portfolio/zirbana/Zirbana.g.cs", "net10.0"]
)]
#[tokio::test]
async fn a_project_that_fits_no_app_file_is_refused_by_name_with_the_reason(#[case] files: &[(&str, &str)], #[case] words: &[&str]) {
    let stated = files.first().map_or_default(|(project, _)| *project);
    assert_matches!(
        located(files, &source(stated)).await,
        Err(Failure::Placed(ProjectError::Refused { project, reason })) if project == Path::new(FOLDER).join(stated) && words.iter().all(|word| reason.contains(word)),
        "{files:?}"
    );
}

#[rstest]
#[case::node(json!({ "node": { "path": "apps/absent" } }), "apps/absent")]
#[case::python(json!({ "python": { "path": "apps/absent" } }), "apps/absent")]
#[case::rust(json!({ "rust": { "path": "apps/absent" } }), "apps/absent/Cargo.toml")]
#[case::crate_without_a_manifest(json!({ "rust": { "path": FOLDER } }), "apps/portfolio/Cargo.toml")]
#[case::dotnet(json!({ "dotnet": { "path": "apps/portfolio/Absent.csproj" } }), "apps/portfolio/Absent.csproj")]
#[case::static_files(json!({ "files": { "folder": "apps/absent" } }), "apps/absent")]
#[case::static_files_of_a_build(json!({ "files": { "folder": "dist", "from": { "node": { "path": "apps/absent" } } } }), "apps/absent")]
#[tokio::test]
async fn a_path_that_leads_nowhere_is_named(#[case] source: Value, #[case] want: &str) {
    assert_matches!(located(&[], &source).await, Err(Failure::Placed(ProjectError::Inaccessible { path, source })) if path == Path::new(want) && source.kind() == io::ErrorKind::NotFound);
}

#[tokio::test]
async fn projects_that_could_each_compile_the_file_are_named_together() {
    let refused = located(&[("tsconfig.server.json", r#"{ "include": ["server"] }"#), ("tsconfig.worker.json", r#"{ "include": ["worker"] }"#)], &source("tsconfig.json")).await;
    let names = |reason: &str| ["tsconfig.server.json", "tsconfig.worker.json"].iter().all(|config| reason.contains(config));
    assert_matches!(refused, Err(Failure::Placed(ProjectError::Refused { project, reason })) if project == Path::new(FOLDER) && names(&reason));
}

#[tokio::test]
async fn a_folder_is_no_project_file_of_dotnet() {
    let refused = located(&[], &json!({ "dotnet": { "path": FOLDER } })).await;
    assert_matches!(refused, Err(Failure::Placed(ProjectError::Refused { project, reason })) if project == Path::new(FOLDER) && reason.contains("`.csproj`"));
}

#[tokio::test]
async fn a_dotnet_project_without_its_build_secret_is_refused_and_one_in_another_language_needs_no_file() -> Result<(), Failure> {
    let (_temp, root) = tree(&[("Api.csproj", "<Project/>"), ("Api.fsproj", "<Project/>")])?;
    let project = |name: &str, extension: &str| app(name, &json!({ "dotnet": { "path": format!("{FOLDER}/Api.{extension}"), "secrets": { "FEED": { "secret": {} } } } }));
    let apps = [project("typed", "csproj")?, project("functional", "fsproj")?];
    let located = source_tree(&root).locate(&apps, |_, _| None).await?;
    assert_matches!(located.as_slice(), [(app, Err(ProjectError::Refused { reason, .. }))] if app.id.name().as_ref() == "typed" && reason.contains("`FEED`"));
    Ok(())
}

#[tokio::test]
async fn a_binary_the_crate_does_not_have_is_refused() {
    let refused = located(&[("Cargo.toml", cargo!("")), ("src/main.rs", "")], &json!({ "rust": { "path": FOLDER, "bin": "tiles" } })).await;
    assert_matches!(refused, Err(Failure::Placed(ProjectError::Refused { reason, .. })) if reason.contains("`tiles`"));
}

#[rstest]
#[case::library(cargo!("[lib]\nname = \"resources\"\n"), "its library")]
#[case::dependency(cargo!("[dependencies]\nresources = { package = \"tiles\", version = \"1\" }\n"), "its dependency `tiles`")]
#[tokio::test]
async fn a_rust_app_that_uses_the_name_of_the_module_is_told_who_holds_it(#[case] manifest: &str, #[case] want: &str) {
    let refused = located(&beside(("Cargo.toml", manifest), &["src/main.rs", "src/lib.rs"]), &source("Cargo.toml")).await;
    assert_matches!(refused, Err(Failure::Placed(ProjectError::Taken { holder, .. })) if holder == want, "{manifest}");
}

#[rstest]
#[case::no_dependency(cargo!(""), json!({ "type": "string" }), Some("`serde`"))]
#[case::dependency_without_its_derives(cargo!("[dependencies]\nserde = \"1\""), json!({ "type": "string" }), Some("`derive`"))]
#[case::feature_of_the_dependency(cargo!("[dependencies]\nserde = { version = \"1\", features = [\"derive\"] }"), json!({ "type": "string" }), None)]
#[case::default_feature_of_the_app(cargo!("[features]\ndefault = [\"messages\"]\nmessages = [\"serde/derive\"]\n\n[dependencies]\nserde = \"1\""), json!({ "type": "string" }), None)]
#[case::values_of_any_type(cargo!("[dependencies]\nserde = { version = \"1\", features = [\"derive\"] }"), json!({ "type": "array" }), Some("`serde_json`"))]
#[case::values_of_any_type_with_their_crate(cargo!("[dependencies]\nserde = { version = \"1\", features = [\"derive\"] }\nserde_json = \"1\""), json!({ "type": "array" }), None)]
#[tokio::test]
async fn a_rust_app_with_messages_needs_the_crates_its_types_use(#[case] manifest: &str, #[case] message: Value, #[case] missing: Option<&str>) -> Result<(), Failure> {
    let (_temp, root) = tree(&beside(("Cargo.toml", manifest), &["src/main.rs"]))?;
    let app = serde_path_to_error::deserialize::<_, App>(json!({ "id": "app:portfolio", "source": source("Cargo.toml"), "resources": { "sent": { "queue": { "message": message } } } }))?;
    let located = source_tree(&root).locate([&app], |_, _| None).await?;
    let refusal = match located.as_slice() {
        [(_, Ok(_))] => None,
        [(_, Err(ProjectError::Refused { reason, .. }))] => Some(reason),
        _ => return Err(Failure::Unplaced { project: root }),
    };
    assert_eq!(refusal.map(|reason| missing.is_some_and(|missing| reason.contains(missing))), missing.map(|_| true), "{manifest} is refused with {refusal:?}");
    Ok(())
}

#[rstest]
#[case::release_of_the_engine(r#""0.14""#, true)]
#[case::pinned_patch_of_it(r#""=0.14.2""#, true)]
#[case::range_within_it(r#"">=0.14.3, <0.15""#, true)]
#[case::earlier_release(r#""0.13""#, false)]
#[case::later_release(r#""0.15""#, false)]
#[case::dependency_the_app_can_lack(r#"{ version = "0.14", optional = true }"#, false)]
#[tokio::test]
async fn a_client_counts_on_a_crate_in_the_release_its_code_is_written_for(#[case] requirement: &str, #[case] is_usable: bool) -> Result<(), Failure> {
    let manifest = format!("{}[dependencies]\nprost = {requirement}\n", cargo!(""));
    let reader = located(&[("Cargo.toml", &manifest), ("src/main.rs", "")], &source("Cargo.toml")).await?;
    assert_eq!(reader.features.contains("prost"), is_usable, "{requirement}");
    Ok(())
}

#[rstest]
#[case::program_outside_the_search_path("Api.csproj", "<Project/>", Some("/absent"), "Install `dotnet`")]
#[case::workspace_without_typescript("tsconfig.json", "{}", None, "7.1 or later")]
#[tokio::test]
async fn a_missing_tool_is_named_with_the_way_to_get_it(#[case] project: &str, #[case] text: &str, #[case] path: Option<&str>, #[case] advice: &str) -> Result<(), Failure> {
    let (_temp, root) = tree(&[(project, text)])?;
    let app = app("portfolio", &source(project))?;
    let located = SourceTree { root: &root, toolchain: Toolchain { path: path.map(OsStr::new), .. }, .. }.locate([&app], |_, _| None).await?;
    assert_matches!(located.as_slice(), [(_, Err(ProjectError::Unavailable { reason, .. }))] if reason.contains(advice));
    Ok(())
}

#[tokio::test]
async fn one_app_that_cannot_be_placed_hides_no_other_file() -> Result<(), Failure> {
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
    let node = |name: &str, folder: &str| app(name, &json!({ "node": { "path": format!("{FOLDER}/{folder}") } }));
    let rust = |bin: &str| app(bin, &json!({ "rust": { "path": format!("{FOLDER}/bins"), "bin": bin } }));
    let apps = [node("broken", "broken")?, node("refused", "refused")?, node("whole", "whole")?, node("alias", "linked")?, rust("first")?, rust("second")?];
    let located = source_tree(&root).locate(&apps, |_, _| None).await?;
    let [(_, broken), (_, refused), (_, whole), (_, alias), (_, first), (_, second)] = located.as_slice() else { return Err(Failure::Unplaced { project: root }) };
    assert_matches!(broken, Err(ProjectError::Unavailable { reason, .. }) if reason.contains("no compiler here"));
    assert_matches!(refused, Err(ProjectError::Refused { project, .. }) if project == Path::new("apps/portfolio/refused/tsconfig.json"));
    assert_matches!(whole, Ok(Reader { path, .. }) if path == Path::new("apps/portfolio/whole/zirbana/resources.ts"));
    assert_matches!(alias, Err(ProjectError::Taken { holder, .. }) if holder == "app `whole`");
    assert_matches!((first, second), (Ok(_), Err(ProjectError::Taken { holder, .. })) if holder == "app `first`");
    Ok(())
}

// --- [WRITING]

#[rstest]
#[case::compiled_code_beside_it("zirbana/resources.ts", &[("zirbana/__pycache__/resources.pyc", "")], true)]
#[case::typescript_beside_a_rule_the_team_edited("zirbana/resources.ts", &[("zirbana/resources.ts", WRITTEN), ("zirbana/.gitignore", "*.log\n")], true)]
#[case::python("app_resources/__init__.py", &[("app_resources/__init__.py", "\"\"\"Resources of app `portfolio`, written by `zirbana generate`.\"\"\"\n")], true)]
#[case::csharp("zirbana/Zirbana.g.cs", &[("zirbana/Zirbana.g.cs", "// <auto-generated/>\n// Resources of app `portfolio`, written by `zirbana generate`.\n")], true)]
#[case::file_of_the_team_that_quotes_our_heading("zirbana/resources.ts", &[("zirbana/resources.ts", "import a from 'a';\n\n\nconst text = 'written by `zirbana generate`';\n")], false)]
#[tokio::test]
async fn a_file_is_replaced_when_the_engine_wrote_it(#[case] path: &str, #[case] files: &[(&str, &str)], #[case] is_written: bool) -> Result<(), Failure> {
    let (_temp, root) = tree(files)?;
    let (root, app) = (root.join(FOLDER), app("portfolio", &source(""))?);
    let written = source_tree(&root).write(slice::from_ref(&app), [(app.id.name(), path, "export {};\n".to_owned())]).await;
    let refused = written.as_ref().is_err_and(|refusals| matches!(refusals.first(), (Some(name), ProjectError::Taken { .. }) if name == app.id.name()));
    let is_new = fs_err::read_to_string(root.join(path)).is_ok_and(|text| text == "export {};\n");
    assert_eq!((is_new, refused), (is_written, !is_written), "{files:?}: {written:?}");
    Ok(())
}

#[rstest]
#[case::by_a_file("desk/resources.ts", "OWNED = 7\n")]
#[case::by_rules("desk/.gitignore", "*.tmp\n")]
#[tokio::test]
async fn a_run_names_every_folder_the_team_holds_and_changes_no_file(#[case] path: &str, #[case] text: &str) -> Result<(), Failure> {
    let (_temp, root) = tree(&[(path, text), ("shop/notes.txt", "")])?;
    let (root, apps) = (root.join(FOLDER), [app("portfolio", &source(""))?, app("shop", &source(""))?, app("desk", &source(""))?]);
    let files = apps.iter().map(|app| (app.id.name(), format!("{}/resources.ts", app.id.name()), "export {};\n".to_owned()));
    let refused = source_tree(&root).write(&apps, files).await.err().map_or_else(Vec::new, Vec::from);
    let refused = refused.iter().map(|(app, _)| app.as_ref().map(AsRef::as_ref)).collect::<Vec<_>>();
    assert_eq!(refused, [Some("desk"), Some("shop")]);
    assert_eq!((fs_err::read_to_string(root.join(path))?.as_str(), fs_err::exists(root.join("portfolio"))?), (text, false));
    Ok(())
}

#[tokio::test]
async fn a_record_that_cannot_be_read_is_named() -> Result<(), Failure> {
    let (_temp, root) = tree(&[("../../.zirbana/generated.json", "{")])?;
    let refused = source_tree(&root).write(&[], [(app("portfolio", &source(""))?.id.name(), "zirbana/resources.ts", String::new())]).await.map_err(first);
    assert_matches!(refused, Err(ProjectError::Inaccessible { path, .. }) if path == Path::new(".zirbana/generated.json"));
    Ok(())
}

#[tokio::test]
async fn a_file_that_goes_leaves_those_beside_and_below_it() -> Result<(), Failure> {
    let ((_temp, root), app) = (tree(&[])?, app("portfolio", &source(""))?);
    let write = async |paths: &[&str]| {
        let files = paths.iter().map(|path| (app.id.name(), *path, "export {};\n".to_owned()));
        source_tree(&root).write(slice::from_ref(&app), files).await.map_err(first)
    };
    let [messages, resources, below] = ["zirbana/messages.ts", "zirbana/resources.ts", "zirbana/web/resources.ts"];
    write(&[messages, resources]).await?;
    assert_eq!(write(&[resources]).await?, Written { files: vec![root.join(resources)], removed: vec![root.join(messages)], kept: Vec::new(), .. });
    assert_eq!(write(&[below]).await?.removed, [root.join(resources)]);
    assert!(fs_err::exists(root.join(below))?);
    Ok(())
}

#[tokio::test]
async fn a_second_run_repairs_an_edited_file_alone() -> Result<(), Failure> {
    let (_temp, root) = tree(&[])?;
    let (root, apps, text) = (root.join(FOLDER), [app("portfolio", &source(""))?, app("desk", &source(""))?], "export {};\n");
    let write = async || {
        let files = apps.iter().map(|app| (app.id.name(), format!("{}/resources.ts", app.id.name()), text.to_owned()));
        source_tree(&root).write(&apps, files).await.map_err(first)
    };
    let written = write().await?;
    let [edited, beside] = ["portfolio", "desk"].map(|folder| root.join(folder).join("resources.ts"));
    let rules = edited.with_file_name(".gitignore");
    fs_err::remove_file(&rules)?;
    fs_err::write(&edited, "edited")?;
    fs_err::File::open(&beside)?.into_file().set_modified(SystemTime::UNIX_EPOCH)?;
    assert_eq!(write().await?, written);
    let left = (fs_err::exists(rules)?, fs_err::read_to_string(edited)?, fs_err::metadata(beside)?.modified()?);
    assert_eq!(left, (false, text.to_owned(), SystemTime::UNIX_EPOCH), "rules the team removed, the edited file and the one beside it");
    Ok(())
}

#[rstest]
#[case::untouched(&[], &["resources.ts"], &[], &[])]
#[case::compiled_code_beside_it(&[("__pycache__/resources.pyc", "")], &["resources.ts"], &[], &[])]
#[case::other_file_beside_it(&[("helper.ts", "")], &["resources.ts"], &[""], &["helper.ts"])]
#[case::text_the_team_changed(&[("resources.ts", "changed")], &[], &["resources.ts"], &[".gitignore", "resources.ts"])]
#[tokio::test]
async fn a_file_no_app_needs_goes_and_what_the_team_changed_or_added_stays(
    #[case] edits: &[(&str, &str)],
    #[case] removed: &[&str],
    #[case] kept: &[&str],
    #[case] left: &[&str],
    #[values("removed", "moved", "an_image")] change: &str,
) -> Result<(), Failure> {
    let ((_temp, root), app) = (tree(&[])?, app("portfolio", &source(""))?);
    let (tree, folder, text) = (source_tree(&root), root.join("former"), "export {};\n".to_owned());
    tree.write(slice::from_ref(&app), [(app.id.name(), "former/resources.ts", text.clone())]).await.map_err(first)?;
    edits.iter().try_for_each(|(path, edited)| {
        fs_err::create_dir_all(folder.join(path).with_file_name(""))?;
        fs_err::write(folder.join(path), edited)
    })?;
    let (apps, file) = match change {
        "moved" => (vec![app.clone()], Some((app.id.name(), "present/resources.ts", text))),
        "an_image" => (vec![self::app("portfolio", &json!({ "image": { "reference": format!("ghcr.io/acme/portfolio@sha256:{}", "0".repeat(64)) } }))?], None),
        _ => (Vec::new(), None),
    };
    let files = file.iter().map(|(_, path, _)| root.join(path)).collect();
    let written = tree.write(&apps, file.clone()).await.map_err(first)?;
    let within = |paths: &[&str]| paths.iter().map(|path| if path.is_empty() { folder.clone() } else { folder.join(path) }).collect::<Vec<_>>();
    let stands = [".gitignore", "helper.ts", "resources.ts", "__pycache__"].into_iter().filter_map(|path| fs_err::exists(folder.join(path)).map(|stands| stands.then_some(path)).transpose());
    assert_eq!(
        (written, stands.collect::<io::Result<Vec<_>>>()?.as_slice(), fs_err::exists(&folder)?),
        (Written { files, removed: within(removed), kept: within(kept), .. }, left, !left.is_empty()),
        "{edits:?}, {change}"
    );
    let again = tree.write(&apps, file).await.map_err(first)?;
    assert_eq!((again.removed, again.kept), (Vec::new(), Vec::new()), "a path is forgotten once it is settled");
    Ok(())
}

#[tokio::test]
async fn files_of_one_app_join_a_folder_the_record_forgot_and_leave_it_together() -> Result<(), Failure> {
    let ((_temp, root), app) = (tree(&[])?, app("portfolio", &source(""))?);
    let (tree, text) = (source_tree(&root), WRITTEN.to_owned());
    let write = async |apps: &[App], paths: &[&str]| tree.write(apps, paths.iter().map(|path| (app.id.name(), *path, text.clone()))).await.map_err(first);
    let paths = ["zirbana/parts/shared.ts", "zirbana/messages.ts", "zirbana/resources.ts"];
    write(slice::from_ref(&app), &paths[2..]).await?;
    fs_err::remove_dir_all(root.join(".zirbana"))?;
    let files = paths.map(|path| root.join(path)).to_vec();
    assert_eq!(write(slice::from_ref(&app), &paths).await?, Written { files: files.clone(), removed: Vec::new(), kept: Vec::new(), .. });
    assert_eq!(write(&[], &[]).await?, Written { files: Vec::new(), removed: files, kept: Vec::new(), .. });
    assert!(!fs_err::exists(root.join("zirbana"))?);
    Ok(())
}

#[tokio::test]
async fn files_below_a_reader_follow_its_rules_and_leave_no_folder_behind() -> Result<(), Failure> {
    let ((_temp, root), app) = (tree(&[])?, app("portfolio", &source(""))?);
    let write = async |paths: &[&str]| source_tree(&root).write(slice::from_ref(&app), paths.iter().map(|path| (app.id.name(), *path, WRITTEN.to_owned()))).await.map_err(first);
    let [below, reader] = ["zirbana/clients/stock/v1/stock_pb.ts", "zirbana/resources.ts"];
    write(&[below, reader]).await?;
    assert_eq!(["zirbana", "zirbana/clients", "zirbana/clients/stock/v1"].map(|folder| fs_err::exists(root.join(folder).join(".gitignore")).ok()), [Some(true), Some(false), Some(false)]);
    assert_eq!((write(&[reader]).await?.removed, fs_err::exists(root.join("zirbana/clients"))?), (vec![root.join(below)], false));
    Ok(())
}

#[tokio::test]
async fn a_moved_app_keeps_its_file_when_its_former_folder_links_to_the_new_one() -> Result<(), Failure> {
    let ((_temp, root), app) = (tree(&[])?, app("portfolio", &source(""))?);
    let write = async |path: &str| source_tree(&root).write(slice::from_ref(&app), [(app.id.name(), path, "export {};\n".to_owned())]).await.map_err(first);
    write("former/resources.ts").await?;
    fs_err::rename(root.join("former"), root.join("present"))?;
    fs_err::os::unix::fs::symlink("present", root.join("former"))?;
    let file = root.join("present/resources.ts");
    assert_eq!((write("present/resources.ts").await?, fs_err::exists(&file)?), (Written { files: vec![file], removed: Vec::new(), kept: Vec::new(), .. }, true));
    Ok(())
}

#[tokio::test]
async fn a_folder_above_a_linked_app_is_found_behind_the_link() -> Result<(), Failure> {
    let (_temp, root) =
        tree(&[("../../services/api/pyproject.toml", "[project]\nname = \"api\"\n\n[tool.uv.build-backend]\nmodule-root = \"../shared/src\""), ("../../services/shared/src/api/__init__.py", "")])?;
    fs_err::os::unix::fs::symlink("../services/api", root.join("apps/api"))?;
    let api = app("api", &json!({ "python": { "path": "apps/api" } }))?;
    let files = source_tree(&root).locate([&api], |_, _| None).await?;
    assert_matches!(files.as_slice(), [(_, Ok(Reader { path, .. }))] if path == Path::new("services/shared/src/api/app_resources/__init__.py"));
    Ok(())
}

#[tokio::test]
async fn an_app_that_a_link_leads_out_of_the_tree_is_refused() -> Result<(), Failure> {
    let ((_temp, root), (_outside, elsewhere)) = (tree(&[])?, tree(&[("main.py", "")])?);
    fs_err::os::unix::fs::symlink(elsewhere.join(FOLDER), root.join("apps/linked"))?;
    let linked = app("linked", &json!({ "python": { "path": "apps/linked" } }))?;
    let located = source_tree(&root).locate([&linked], |_, _| None).await?;
    assert_matches!(located.as_slice(), [(_, Err(ProjectError::Refused { reason, .. }))] if reason.contains("outside the source tree"));
    Ok(())
}

#[tokio::test]
async fn a_build_from_another_tree_reads_projects_there_and_served_folders_in_the_checkout() -> Result<(), Failure> {
    let ((_temp, root), (_archive, build)) = (tree(&[("public/index.html", "")])?, tree(&[("Cargo.toml", cargo!("")), ("src/lib.rs", "")])?);
    let apps = [app("built", &source("Cargo.toml"))?, app("served", &json!({ "files": { "folder": format!("{FOLDER}/public") } }))?];
    let located = SourceTree { build_root: Some(&build), ..source_tree(&root) }.locate(&apps, |_, _| None).await?;
    let paths = located.into_iter().map(|(_, reader)| reader.map(|reader| reader.path)).collect::<Result<Vec<_>, _>>()?;
    assert_eq!(paths, ["src/resources/mod.rs", "public/zirbana/resources.ts"].map(|path| Path::new(FOLDER).join(path)));
    Ok(())
}

#[tokio::test]
async fn runs_that_write_new_files_at_once_all_succeed_and_leave_each_whole() -> Result<(), Failure> {
    let (_temp, root) = tree(&[])?;
    let (tree, text) = (source_tree(&root), "whole ".repeat(2_000));
    let apps = (0..32).map(|index| app(&format!("app-{index}"), &source(""))).collect::<Result<Vec<_>, _>>()?;
    let file = |app: &App| format!("{}/resources.ts", app.id.name());
    let runs = (0..4).flat_map(|_| &apps).map(|app| tree.write(&apps, [(app.id.name(), file(app), text.clone())]));
    let refused = join_all(runs).await.into_iter().filter_map(Result::err).map(|refusals| first(refusals).to_string()).collect::<Vec<_>>();
    let torn = apps.iter().map(file).filter(|file| fs_err::read_to_string(root.join(file)).ok().as_ref() != Some(&text)).collect::<Vec<_>>();
    assert_eq!((refused, torn), (Vec::new(), Vec::new()));
    let last = tree.write(&[], iter::empty::<(_, &str, _)>()).await.map_err(first)?;
    let recorded = last.removed.into_iter().collect::<BTreeSet<_>>();
    assert_eq!(recorded, apps.iter().map(|app| root.join(file(app))).collect(), "files that runs at once recorded");
    Ok(())
}
