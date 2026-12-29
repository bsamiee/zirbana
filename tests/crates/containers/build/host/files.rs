use core::assert_matches;
use std::collections::BTreeMap;
use std::io::{self, Read};

use nonempty_collections::NEVec;
use rstest::rstest;
use tempfile::TempDir;
use zirbana_build::ecosystems::evaluation::Evaluation;
use zirbana_build::{Build, BuildError, Capture, Content, Destination, Dockerfile, Files, Image, VariableName, WorkingTree};
use zirbana_docker::{Docker, containers::temporary::IMAGES};
use zirbana_registry::{AuthConfig, Client};

use super::{Outcome, engine, loaded, repository, run, unique};

// --- [FIXTURES] ------------------------------------------------------------------------

async fn captured(docker: &Docker, checkout: &TempDir, recipe: &str, secrets: &[&str]) -> Outcome<Capture> {
    fs_err::write(checkout.path().join("Dockerfile"), recipe)?;
    let secrets = secrets.iter().map(|name| name.parse::<VariableName>()).collect::<Result<_, _>>()?;
    let image = Image { content: Content::Dockerfile(Dockerfile { path: "Dockerfile".into(), secrets, .. }), platforms: NEVec::new(docker.daemon().await?.platform), .. };
    Ok(WorkingTree::read(checkout.path(), None).await?.capture(&image, async |_: Evaluation<'_>| Ok::<_, BuildError>(Vec::new())).await?)
}

// --- [TESTS] ---------------------------------------------------------------------------

#[tokio::test]
async fn a_dockerfile_reads_the_epoch_of_the_image_it_builds() -> Outcome<()> {
    let (docker, checkout) = (engine()?, TempDir::new()?);
    let recipe = format!("FROM {}\nUSER 0\nARG SOURCE_DATE_EPOCH\nRUN echo \"$SOURCE_DATE_EPOCH\" > /epoch\nENTRYPOINT [\"cat\"]\n", IMAGES.curl);
    let capture = captured(&docker, &checkout, &recipe, &[]).await?;
    let image = loaded(&docker, &capture, &repository()?).await.map_err(|failures| format!("{failures:?}"))?;
    assert_eq!(String::from_utf8(run(&image, &["/epoch"])?.stdout)?, "0\n", "epoch in {}", image.reference);
    Ok(())
}

#[tokio::test]
async fn a_dockerfile_mounts_a_secret_that_is_not_text() -> Outcome<()> {
    let (docker, checkout, folder, keystore) = (engine()?, TempDir::new()?, TempDir::new()?, vec![0xFE, 0xFF, 0x00, b'\n', 0x80]);
    let recipe = format!("FROM {} AS build\nUSER 0\nRUN --mount=type=secret,id=KEYSTORE,required=true cp /run/secrets/KEYSTORE /keystore\nFROM scratch\nCOPY --from=build /keystore .\n", IMAGES.curl);
    let capture = captured(&docker, &checkout, &recipe, &["KEYSTORE"]).await?;
    let (registry, repository, engines) = (Client::new(AuthConfig::default()), repository()?, NEVec::new(&docker));
    let secrets = &BTreeMap::from([("KEYSTORE".to_owned(), keystore.clone().into())]);
    let archive = folder.path().join("files.tar");
    capture.files(Files::Stage, &Build { registry: &registry, repository: &repository, destination: Destination::Engines(&engines), secrets, .. }, &archive).await?;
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
    let capture = captured(&docker, &checkout, &recipe, &[]).await?;
    let (registry, repository, engines, folder) = (Client::new(AuthConfig::default()), repository()?, NEVec::new(&docker), TempDir::new()?);
    let build = Build { registry: &registry, repository: &repository, destination: Destination::Engines(&engines), .. };
    let archive = folder.path().join("files.tar");
    capture.files(files, &build, &archive).await?;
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
    assert_eq!(fs_err::read_dir(folder.path())?.count(), 1, "nothing beside the archive");
    let unknown = capture.files(Files::Difference { from: "workspace", to: "absent" }, &build, &folder.path().join("absent.tar")).await;
    assert_matches!(unknown, Err(BuildError::Solve { .. }));
    assert_eq!(fs_err::read_dir(folder.path())?.count(), 1, "nothing of the failed build");
    Ok(())
}
