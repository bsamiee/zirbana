use core::assert_matches;
use std::collections::BTreeMap;
use std::io::{self, Read};

use fs_err::tokio::File;
use rstest::rstest;
use tempfile::TempDir;
use zirbana_build::{Build, BuildError, Builder, Capture, Content, Dockerfile, Files, Image, Variable, VariableName};
use zirbana_docker::containers::temporary::IMAGES;
use zirbana_registry::Client;

use super::{Outcome, engine, unique};
use crate::capture;

// --- [FIXTURES] ------------------------------------------------------------------------

async fn captured(checkout: &TempDir, recipe: &str, dockerfile: Dockerfile) -> Outcome<Capture> {
    fs_err::write(checkout.path().join(&dockerfile.path), recipe)?;
    let image = Image { content: Content::Dockerfile(dockerfile), .. };
    Ok(capture(checkout.path(), &image).await?)
}

// --- [TESTS] ---------------------------------------------------------------------------

#[tokio::test]
async fn a_dockerfile_mounts_a_secret_that_is_not_text() -> Outcome<()> {
    let (docker, checkout, folder, keystore) = (engine()?, TempDir::new()?, TempDir::new()?, vec![0xFE, 0xFF, 0x00, b'\n', 0x80]);
    let recipe = format!("FROM {} AS build\nUSER 0\nRUN --mount=type=secret,id=KEYSTORE,required=true cp /run/secrets/KEYSTORE /keystore\nFROM scratch\nCOPY --from=build /keystore .\n", IMAGES.curl);
    let name = "KEYSTORE".parse::<VariableName>()?;
    let capture = captured(&checkout, &recipe, Dockerfile { path: "Dockerfile".into(), variables: [(name.clone(), Variable::Secret)].into(), .. }).await?;
    let (registry, builders) = (Client::default(), [Builder::docker(&docker).await?]);
    let secrets = &BTreeMap::from([(name, keystore.clone().into())]);
    let archive = folder.path().join("files.tar");
    capture.files(&docker.daemon().await?.platform, Files::Stage, &Build { builders: &builders, registry: &registry, secrets, .. }, File::create(&archive).await?).await?;
    let mut archive = tar::Archive::new(fs_err::File::open(&archive)?);
    let read = |entry: io::Result<tar::Entry<'_, _>>| {
        let mut bytes = Vec::new();
        entry?.read_to_end(&mut bytes)?;
        Ok(bytes)
    };
    let contents = archive.entries()?.map(read).collect::<io::Result<Vec<_>>>()?;
    assert_eq!(contents.last(), Some(&keystore));
    Ok(())
}

#[rstest]
#[case::last_stage(Files::Stage, &["opt/app/made"])]
#[case::difference(Files::Difference { from: "workspace", to: "build" }, &["repo/kept/changed", "repo/made", "repo/source.txt"])]
#[tokio::test]
async fn a_build_leaves_the_files_of_its_stages_in_one_archive(#[case] files: Files<'static>, #[case] expected: &[&str]) -> Outcome<()> {
    let (docker, checkout, word) = (engine()?, TempDir::new()?, unique("files"));
    let recipe = format!(
        "FROM {} AS workspace\nUSER 0\nWORKDIR /repo\nRUN mkdir kept && echo old | tee kept/same kept/changed kept/removed\n\
         FROM workspace AS build\nCOPY source.txt .\nRUN chmod 644 kept/same && cp source.txt kept/changed && rm kept/removed && cp source.txt made\n\
         FROM scratch\nCOPY --from=build /repo/made /opt/app/made\n",
        IMAGES.curl
    );
    fs_err::write(checkout.path().join("source.txt"), &word)?;
    let capture = captured(&checkout, &recipe, Dockerfile { path: "Dockerfile".into(), .. }).await?;
    let (registry, builders, folder) = (Client::default(), [Builder::docker(&docker).await?], TempDir::new()?);
    let (platform, build) = (docker.daemon().await?.platform, Build { builders: &builders, registry: &registry, .. });
    let archive = folder.path().join("files.tar");
    capture.files(&platform, files, &build, File::create(&archive).await?).await?;
    let mut contents = BTreeMap::new();
    for entry in tar::Archive::new(fs_err::File::open(&archive)?).entries()? {
        let mut entry = entry?;
        let path = entry.path()?.display().to_string();
        if entry.header().entry_type().is_file() {
            let (mut text, time) = (String::new(), entry.header().mtime()?);
            entry.read_to_string(&mut text)?;
            contents.insert(path, (text, time > 0));
        }
    }
    assert_eq!(contents, expected.iter().map(|&path| (path.to_owned(), (word.clone(), true))).collect(), "files of {files:?}");
    let unknown = capture.files(&platform, Files::Difference { from: "workspace", to: "absent" }, &build, tokio::io::sink()).await;
    assert_matches!(unknown, Err(BuildError::Solve { step: None, reason, .. }) if reason.contains("absent"), "a stage that the Dockerfile lacks");
    Ok(())
}
