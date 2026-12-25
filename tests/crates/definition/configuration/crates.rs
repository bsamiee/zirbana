use core::assert_matches;
use std::path::Path;

use rstest::rstest;
use serde_json::json;
use tempfile::TempDir;
use zirbana::app::App;
use zirbana_configuration::{ProjectError, SourceTree};

use super::Failure;

// --- [FIXTURES] ------------------------------------------------------------------------

const PACKAGE: &str = "[workspace]\n\n[package]\nname = \"tiler\"\nversion = \"0.1.0\"\nedition = \"2024\"\n";
const MAIN: &str = "src/main.rs";
const IMPORT: &str = "src/bin/import.rs";
const LIBRARY: &str = "src/core/lib.rs";

async fn located(manifest: &str, files: &[&str], bin: Option<&str>) -> Result<String, Failure> {
    let folder = TempDir::new()?;
    let root = fs_err::canonicalize(folder.path())?;
    files.iter().try_for_each(|file| {
        fs_err::create_dir_all(root.join(file).with_file_name(""))?;
        fs_err::write(root.join(file), "")
    })?;
    fs_err::write(root.join("Cargo.toml"), [PACKAGE, manifest].concat())?;
    let app = serde_path_to_error::deserialize::<_, App>(json!({ "id": "app:tiler", "source": { "rust": { "path": ".", "bin": bin } } }))?;
    let located = SourceTree { root: &root, .. }.locate([&app]).await?.pop().map(|(_, file)| file);
    let file = located.transpose()?.ok_or_else(|| Failure::Unplaced { project: root.clone() })?;
    Ok(file.path.strip_prefix(&root).unwrap_or(&file.path).display().to_string())
}

// --- [TESTS] ---------------------------------------------------------------------------

#[rstest]
#[case::only_binary("", &[MAIN], None, "src/resources/mod.rs")]
#[case::default_binary("default-run = \"import\"\n", &[MAIN, IMPORT], None, "src/bin/resources/mod.rs")]
#[case::library_before_binaries("[lib]\npath = \"src/core/lib.rs\"\n", &[MAIN, LIBRARY], None, "src/core/resources/mod.rs")]
#[case::library_for_other_languages("[lib]\ncrate-type = [\"cdylib\"]\n", &["src/lib.rs"], None, "src/resources/mod.rs")]
#[case::binary_beside_a_library_it_cannot_link("[lib]\ncrate-type = [\"cdylib\"]\n", &["src/lib.rs", IMPORT], None, "src/bin/resources/mod.rs")]
#[case::named_binary_before_library("default-run = \"tiler\"\n[lib]\npath = \"src/core/lib.rs\"\n", &[MAIN, IMPORT, LIBRARY], Some("import"), "src/bin/resources/mod.rs")]
#[tokio::test]
async fn a_rust_app_finds_its_module_beside_the_crate_it_runs(#[case] manifest: &str, #[case] files: &[&str], #[case] bin: Option<&str>, #[case] want: &str) -> Result<(), Failure> {
    assert_eq!(located(manifest, files, bin).await?, want);
    Ok(())
}

#[rstest]
#[case::library_of_that_name("[lib]\nname = \"resources\"\n", &[MAIN, "src/lib.rs"], None)]
#[case::dependency_of_that_name("[dependencies]\nresources = { package = \"tiles\", version = \"1\" }\n", &[MAIN], None)]
#[case::module_of_that_name("", &[MAIN, "src/resources.rs"], None)]
#[tokio::test]
async fn a_rust_app_that_uses_the_name_of_the_module_is_told_who_holds_it(#[case] manifest: &str, #[case] files: &[&str], #[case] bin: Option<&str>) {
    let refused = located(manifest, files, bin).await;
    assert!(matches!(&refused, Err(Failure::Placed(ProjectError::Taken { target, .. })) if target.ends_with(Path::new("src/resources/mod.rs"))), "{refused:?}");
}

#[rstest]
#[case::several_binaries(&[MAIN, IMPORT], None)]
#[case::absent_binary(&[MAIN], Some("tiles"))]
#[tokio::test]
async fn a_rust_app_with_no_single_crate_to_run_is_refused(#[case] files: &[&str], #[case] bin: Option<&str>) {
    let refused = located("", files, bin).await;
    assert!(matches!(refused, Err(Failure::Placed(ProjectError::Refused { .. }))), "{refused:?}");
}

#[tokio::test]
async fn binaries_that_share_a_folder_cannot_belong_to_two_apps() -> Result<(), Failure> {
    let folder = TempDir::new()?;
    fs_err::create_dir_all(folder.path().join("src/bin"))?;
    [("Cargo.toml", PACKAGE), ("src/bin/first.rs", ""), ("src/bin/second.rs", "")].into_iter().try_for_each(|(file, text)| fs_err::write(folder.path().join(file), text))?;
    let apps = ["first", "second"].map(|bin| serde_path_to_error::deserialize::<_, App>(json!({ "id": format!("app:{bin}"), "source": { "rust": { "path": ".", "bin": bin } } })));
    let apps = apps.into_iter().collect::<Result<Vec<_>, _>>()?;
    let located = SourceTree { root: folder.path(), .. }.locate(&apps).await?;
    assert_matches!(located.as_slice(), [(_, Ok(_)), (_, Err(ProjectError::Refused { reason, .. }))] if reason.contains("app `first`"));
    Ok(())
}
