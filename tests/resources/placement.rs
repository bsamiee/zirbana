use core::assert_matches;
use std::collections::BTreeSet;
use std::path::{Path, PathBuf};
use std::process::Command;

use rstest::rstest;
use tempfile::TempDir;
use zirbana_codegen::application::project;
use zirbana_codegen::error::CodegenError;

use super::{Failure, ROOT};

const FOLDER: &str = "repo/apps/portfolio";
const PROJECT: &str = "repo/apps/portfolio/tsconfig.json";
const API: &str = "/repo/apps/api";

fn typescript_tree(files: &[(&str, &str)]) -> Result<(TempDir, PathBuf), Failure> {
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

#[rstest]
#[case::no_config(&[("repo/apps/portfolio/tsconfig.tsbuildinfo", "stale compiler state")], "", None)]
#[case::inherited_config_dir(
    &[(PROJECT, r#"{ "extends": "../../tsconfig.base.json" }"#), ("repo/tsconfig.base.json", r#"{ "compilerOptions": { "rootDir": "${configDir}/src" } }"#)],
    "src", Some("tsconfig.json")
)]
#[case::deepest_compiling_project(
    &[(PROJECT, "{}"), ("repo/apps/portfolio/tsconfig.build.json", r#"{ "compilerOptions": { "rootDir": "src", }, }"#)],
    "src", Some("tsconfig.build.json")
)]
#[case::referenced_leaf_project(
    &[
        (PROJECT, r#"{ "files": [], "references": [{ "path": "./worker" }] }"#),
        ("repo/apps/portfolio/worker/tsconfig.json", r#"{ "compilerOptions": { "rootDir": "src", "composite": true }, "include": ["src"] }"#),
    ],
    "worker/src", Some("worker/tsconfig.json")
)]
#[case::app_project_excludes_tooling(
    &[
        ("repo/apps/portfolio/tsconfig.app.json", r#"{ "compilerOptions": { "rootDir": "src" }, "include": ["src"] }"#),
        ("repo/apps/portfolio/tsconfig.node.json", r#"{ "compilerOptions": { "rootDir": "config/deep" }, "include": ["config/deep/*.ts"] }"#),
        ("repo/apps/portfolio/config/deep/setup.ts", "export const setup = true;"),
    ],
    "src", Some("tsconfig.app.json")
)]
#[case::explicit_file_imports_generated_module(
    &[
        ("repo/apps/portfolio/tsconfig.worker.json", r#"{ "compilerOptions": { "rootDir": "worker", "allowImportingTsExtensions": true }, "files": ["worker/main.ts"] }"#),
        ("repo/apps/portfolio/worker/main.ts", "import { resource } from './zirbana/resources.ts'; export const job = resource;"),
    ],
    "worker", Some("tsconfig.worker.json")
)]
#[case::extends_package_config(
    &[(PROJECT, r#"{ "extends": "@acme/tsconfig" }"#), ("repo/node_modules/@acme/tsconfig/tsconfig.json", r#"{ "compilerOptions": { "rootDir": "${configDir}/lib" } }"#)],
    "lib", Some("tsconfig.json")
)]
fn typescript_selects_a_root_that_compiles_the_app_file(#[case] files: &[(&str, &str)], #[case] source_root: &str, #[case] project_file: Option<&str>) -> Result<(), Failure> {
    let (_temp, root) = typescript_tree(files)?;
    let folder = root.join(FOLDER);
    let written = project::typescript(&folder, Path::new(ROOT))?;
    let expected = folder.join(source_root).join("zirbana/resources.ts");
    assert_eq!(written, expected, "project files {files:?}");
    project_file.map_or(Ok(()), |config| {
        fs_err::create_dir_all(written.with_file_name(""))?;
        fs_err::write(&written, "export const resource = 'portfolio';")?;
        let compiler = Path::new(ROOT).join("node_modules/.bin/tsc");
        let output = Command::new(&compiler).current_dir(&folder).args(["--noEmit", "--listFiles", "--pretty", "false", "-p", config]).output()?;
        let printed = String::from_utf8(output.stdout)?;
        assert_eq!(output.status.code(), Some(0), "{config}: {printed}{}", String::from_utf8_lossy(&output.stderr));
        assert!(printed.lines().any(|file| Path::new(file) == expected), "{config} omitted {} from its source files", expected.display());
        Ok(())
    })
}

#[rstest]
#[case::missing_comma(&[(PROJECT, r#"{ "compilerOptions": { "rootDir": "src" "strict": true } }"#)], "',' expected")]
#[case::root_requires_a_string(&[(PROJECT, r#"{ "compilerOptions": { "rootDir": 3 } }"#)], "TS5024")]
#[case::missing_base(&[(PROJECT, r#"{ "extends": "./absent" }"#)], "./absent")]
#[case::circular_base(&[(PROJECT, r#"{ "extends": "./a.json" }"#), ("repo/apps/portfolio/a.json", r#"{ "extends": "./tsconfig.json" }"#)], "Circular")]
fn typescript_preserves_the_compiler_diagnostic_and_config(#[case] files: &[(&str, &str)], #[case] message: &str) -> Result<(), Failure> {
    let (_temp, root) = typescript_tree(files)?;
    let folder = root.join(FOLDER);
    let config = root.join(PROJECT);
    assert_matches!(
        project::typescript(&folder, Path::new(ROOT)),
        Err(CodegenError::TypeScript { project, diagnostic })
            if project == folder && diagnostic.contains(config.to_string_lossy().as_ref()) && diagnostic.contains(message),
        "compiler should attribute {message:?} to {}", config.display()
    );
    Ok(())
}

#[rstest]
#[case::root_outside_project_tree(&[(PROJECT, r#"{ "compilerOptions": { "rootDir": "../../../outside" } }"#)], "outside")]
#[case::inherited_root_relative_to_base(
    &[(PROJECT, r#"{ "extends": "../../tsconfig.base.json" }"#), ("repo/tsconfig.base.json", r#"{ "compilerOptions": { "rootDir": "src" } }"#)],
    "repo/src"
)]
fn typescript_refuses_a_root_that_excludes_the_selected_app_file(#[case] files: &[(&str, &str)], #[case] stated_root: &str) -> Result<(), Failure> {
    let (_temp, root) = typescript_tree(files)?;
    let folder = root.join(FOLDER);
    let reason = format!("{} states rootDir {}, which holds no {}", root.join(PROJECT).display(), root.join(stated_root).display(), folder.join("zirbana/resources.ts").display());
    assert_matches!(
        project::typescript(&folder, Path::new(ROOT)),
        Err(CodegenError::TypeScript { project, diagnostic }) if project == folder && diagnostic.contains(reason.as_str()),
        "{reason}"
    );
    Ok(())
}

#[rstest]
#[case::uv_src("[project]\nname = \"api\"", &["src/api"], "src/api")]
#[case::uv_normalizes_distribution_name("[project]\nname = \"My.App--Name\"", &["src/my_app_name"], "src/my_app_name")]
#[case::uv_explicit_namespace(
    "[project]\nname = \"api\"\n\n[tool.uv.build-backend]\nmodule-root = \"lib\"\nmodule-name = \"company.service\"",
    &["src/api", "lib/company/service"], "lib/company/service"
)]
#[case::hatchling_prefers_flat_package(
    "[build-system]\nbuild-backend = \"hatchling.build\"\n\n[project]\nname = \"my-api\"",
    &["my_api", "src/my_api"], "my_api"
)]
#[case::hatchling_before_package_creation("[build-system]\nbuild-backend = \"hatchling.build\"\n\n[project]\nname = \"my-api\"", &[], "src/my_api")]
#[case::hatchling_wheel_target_overrides_build_defaults(
    concat!(
        "[build-system]\nbuild-backend = \"hatchling.build\"\n\n[project]\nname = \"api\"\n\n",
        "[tool.hatch.build]\npackages = [\"lib/core\"]\n\n[tool.hatch.build.targets.wheel]\npackages = [\"src/service\"]",
    ),
    &["src/api", "lib/core", "src/service"], "src/service"
)]
#[case::maturin_native_submodule(
    "[build-system]\nbuild-backend = \"maturin\"\n\n[project]\nname = \"my-api\"\n\n[tool.maturin]\npython-source = \"python\"\nmodule-name = \"geo._native\"",
    &["python/geo", "src/my_api"], "python/geo"
)]
fn python_places_resources_inside_the_backend_package(#[case] pyproject: &str, #[case] imports: &[&str], #[case] package: &str) -> Result<(), CodegenError> {
    let folder = Path::new(API);
    let markers = imports.iter().map(|name| folder.join(name).join("__init__.py")).collect::<BTreeSet<_>>();
    assert_eq!(project::packages(folder, pyproject)?.path(&markers), folder.join(package).join("zirbana/__init__.py"), "{pyproject}");
    Ok(())
}

#[rstest]
#[case::missing_project("[tool.uv]\npackage = false", "missing field `project`")]
#[case::uv_modules_listed("[project]\nname = \"api\"\n\n[tool.uv.build-backend]\nmodule-name = [\"api\", \"worker\"]", "expected a string")]
fn python_project_refusals_name_the_file_and_wrong_value(#[case] pyproject: &str, #[case] cause: &str) {
    assert_matches!(
        project::packages(Path::new(API), pyproject),
        Err(CodegenError::Pyproject { config, source })
            if config == Path::new(API).join(project::PYPROJECT) && source.to_string().contains(cause),
        "{pyproject}: {cause}"
    );
}

#[test]
fn python_project_reports_each_declared_import_when_there_is_no_single_owner() {
    let config = "[project]\nname = \"desk\"\nimport-names = [\"admin\", \"desk\", \"desk.worker\"]";
    assert_matches!(
        project::packages(Path::new(API), config),
        Err(CodegenError::PythonPackages { config, packages })
            if config == Path::new(API).join(project::PYPROJECT) && packages == ["admin", "desk"]
    );
}

#[rstest]
#[case::hyphen("apps/api/my-api.csproj", Some("my_api"))]
#[case::leading_digit("apps/api/3d.Api.csproj", Some("_3d.Api"))]
#[case::fsharp("apps/api/Api.fsproj", None)]
fn csharp_uses_dotnet_project_names_and_places_the_file_beside_the_project(#[case] file: &str, #[case] expected_namespace: Option<&str>) {
    let file = Path::new(file);
    let found = project::csharp(file).map(|(path, namespace)| (path, namespace.replace('@', "")));
    let expected = expected_namespace.map(|namespace| (file.with_file_name("zirbana/Zirbana.g.cs"), namespace.to_owned()));
    assert_eq!(found, expected, "{}", file.display());
}
