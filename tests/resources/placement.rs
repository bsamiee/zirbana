use core::assert_matches;
use std::collections::{BTreeMap, BTreeSet};
use std::path::{Path, PathBuf};

use rstest::rstest;
use zirbana_codegen::typescript::Config;
use zirbana_codegen::{CodegenError, csharp, python, typescript};

const FOLDER: &str = "/repo/apps/portfolio";
const PROJECT: &str = "/repo/apps/portfolio/tsconfig.json";
const API: &str = "/repo/apps/api";

fn placed(files: &[(&str, &str)]) -> Result<PathBuf, CodegenError> {
    let configs = files.iter().map(|(path, text)| Config::read(PathBuf::from(path), text).map(|config| (PathBuf::from(path), config))).collect::<Result<BTreeMap<_, _>, _>>()?;
    typescript::path(Path::new(FOLDER), &configs, &BTreeMap::new())
}

fn packaged(pyproject: &str, held: &[&str]) -> Result<PathBuf, CodegenError> {
    let held = held.iter().map(|package| Path::new(package).join("__init__.py")).collect::<BTreeSet<_>>();
    Ok(python::packages(Path::new(API), pyproject)?.path(&held))
}

// --- [PLACEMENT]

#[rstest]
#[case::no_config(&[], FOLDER)]
#[case::root_a_base_states_through_config_dir(
    &[(PROJECT, r#"{ "extends": "../../tsconfig.base.json" }"#), ("/repo/tsconfig.base.json", r#"{ "compilerOptions": { "rootDir": "${configDir}/src" } }"#)],
    "/repo/apps/portfolio/src"
)]
#[case::deepest_root_of_the_projects(&[(PROJECT, "{}"), ("/repo/apps/portfolio/tsconfig.build.json", r#"{ "compilerOptions": { "rootDir": "src", }, }"#)], "/repo/apps/portfolio/src")]
#[case::tooling_project_whose_files_hold_no_app_file(
    &[
        ("/repo/apps/portfolio/tsconfig.app.json", r#"{ "compilerOptions": { "rootDir": "src" }, "include": ["src"] }"#),
        ("/repo/apps/portfolio/tsconfig.node.json", r#"{ "compilerOptions": { "rootDir": "config" }, "include": ["config/*.ts"] }"#),
    ],
    "/repo/apps/portfolio/src"
)]
#[case::project_listing_a_file_of_its_root(
    &[("/repo/apps/portfolio/tsconfig.worker.json", r#"{ "compilerOptions": { "rootDir": "worker" }, "files": ["worker/main.ts"] }"#)],
    "/repo/apps/portfolio/worker"
)]
#[case::base_of_a_package_up_the_tree(
    &[(PROJECT, r#"{ "extends": "@acme/tsconfig" }"#), ("/repo/node_modules/@acme/tsconfig/tsconfig.json", r#"{ "compilerOptions": { "rootDir": "${configDir}/lib" } }"#)],
    "/repo/apps/portfolio/lib"
)]
fn typescript_file_sits_in_the_deepest_root_of_the_projects_holding_it(#[case] files: &[(&str, &str)], #[case] root: &str) -> Result<(), CodegenError> {
    assert_eq!(placed(files)?, Path::new(root).join("zirbana/resources.ts"), "each root as `tsc --showConfig` of TypeScript 7.1 gives it");
    Ok(())
}

#[rstest]
#[case::no_json_with_comments(
    &[(PROJECT, r#"{ "compilerOptions": { "rootDir": "src" "strict": true } }"#)],
    |error: &CodegenError| matches!(error, CodegenError::Text { config, source: _ } if config == Path::new(PROJECT))
)]
#[case::root_of_a_number(
    &[(PROJECT, r#"{ "compilerOptions": { "rootDir": 3 } }"#)],
    |error: &CodegenError| matches!(error, CodegenError::Options { config, source: _ } if config == Path::new(PROJECT))
)]
#[case::extends_naming_no_config_read(
    &[(PROJECT, r#"{ "extends": "./absent" }"#)],
    |error: &CodegenError| matches!(error, CodegenError::Unresolved { config, extends } if config == Path::new(PROJECT) && extends == "./absent")
)]
#[case::configs_extending_each_other(
    &[(PROJECT, r#"{ "extends": "./a.json" }"#), ("/repo/apps/portfolio/a.json", r#"{ "extends": "./tsconfig.json" }"#)],
    |error: &CodegenError| matches!(error, CodegenError::Circular { config } if config == Path::new(PROJECT))
)]
#[case::root_above_the_tree(
    &[(PROJECT, r#"{ "compilerOptions": { "rootDir": "../../../../out" } }"#)],
    |error: &CodegenError| matches!(error, CodegenError::Above { config, path: _, source: _ } if config == Path::new(PROJECT))
)]
#[case::root_a_base_states_from_its_own_folder(
    &[(PROJECT, r#"{ "extends": "../../tsconfig.base.json" }"#), ("/repo/tsconfig.base.json", r#"{ "compilerOptions": { "rootDir": "src" } }"#)],
    |error: &CodegenError| matches!(error, CodegenError::Roots { config, root, place } if config == Path::new(PROJECT) && root == Path::new("/repo/src") && place == Path::new(FOLDER))
)]
fn typescript_config_tsc_refuses_is_refused_naming_it(#[case] files: &[(&str, &str)], #[case] refused: fn(&CodegenError) -> bool) {
    assert_matches!(placed(files), Err(error) if refused(&error), "the refusal and the config it names");
}

#[rstest]
#[case::uv_package_under_src("[project]\nname = \"api\"", &["/repo/apps/api/src/api"], "/repo/apps/api/src/api")]
#[case::uv_name_spelled("[project]\nname = \"My.App--Name\"", &["/repo/apps/api/src/my_app_name"], "/repo/apps/api/src/my_app_name")]
#[case::uv_module_root_before_its_package("[project]\nname = \"api\"\n\n[tool.uv.build-backend]\nmodule-root = \"lib\"", &[], "/repo/apps/api/lib/api")]
#[case::hatchling_root_before_src(
    "[build-system]\nbuild-backend = \"hatchling.build\"\n\n[project]\nname = \"my-api\"",
    &["/repo/apps/api/my_api", "/repo/apps/api/src/my_api"],
    "/repo/apps/api/my_api"
)]
#[case::hatchling_with_no_package_yet("[build-system]\nbuild-backend = \"hatchling.build\"\n\n[project]\nname = \"my-api\"", &[], "/repo/apps/api/src/my_api")]
#[case::hatchling_packages_of_its_wheel_over_its_build(
    concat!(
        "[build-system]\nbuild-backend = \"hatchling.build\"\n\n[project]\nname = \"api\"\n\n",
        "[tool.hatch.build]\npackages = [\"lib/core\"]\n\n[tool.hatch.build.targets.wheel]\npackages = [\"src/service\"]",
    ),
    &["/repo/apps/api/src/api"],
    "/repo/apps/api/src/service"
)]
#[case::maturin_python_source(
    "[build-system]\nbuild-backend = \"maturin\"\n\n[project]\nname = \"my-api\"\n\n[tool.maturin]\npython-source = \"python\"\nmodule-name = \"geo._native\"",
    &[],
    "/repo/apps/api/python/geo"
)]
fn python_file_sits_inside_the_package_its_build_backend_builds(#[case] pyproject: &str, #[case] held: &[&str], #[case] package: &str) -> Result<(), CodegenError> {
    assert_eq!(packaged(pyproject, held)?, Path::new(package).join("zirbana/__init__.py"), "DESIGN's package of the backend, with these `__init__.py` held");
    Ok(())
}

#[rstest]
#[case::no_project_table("[tool.uv]\npackage = false")]
#[case::modules_listed("[project]\nname = \"api\"\n\n[tool.uv.build-backend]\nmodule-name = [\"api\", \"worker\"]")]
fn python_project_naming_no_one_package_is_refused_at_its_path(#[case] pyproject: &str) {
    assert_matches!(packaged(pyproject, &[]), Err(CodegenError::Pyproject { config, source: _ }) if config == Path::new(API).join("pyproject.toml"));
}

#[rstest]
#[case::hyphen("apps/api/my-api.csproj", Some(("apps/api/zirbana/Zirbana.g.cs", "@my_api")))]
#[case::leading_digit("apps/api/3d.Api.csproj", Some(("apps/api/zirbana/Zirbana.g.cs", "@_3d.@Api")))]
#[case::fsharp("apps/api/Api.fsproj", None)]
fn csharp_file_sits_beside_a_csharp_project_in_the_namespace_dotnet_new_writes(#[case] project: &str, #[case] want: Option<(&str, &str)>) {
    assert_eq!(csharp::placed(Path::new(project)), want.map(|(file, namespace)| (PathBuf::from(file), namespace.to_owned())), "project `{project}`");
}
