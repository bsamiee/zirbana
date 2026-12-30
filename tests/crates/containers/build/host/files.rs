use core::assert_matches;
use std::collections::BTreeMap;
use std::io::{self, Read};

use fs_err::tokio::File;
use nonempty_collections::nev;
use oci_spec::distribution::Reference;
use rstest::rstest;
use tempfile::TempDir;
use zirbana_build::{Artifact, Build, BuildContext, BuildError, Builder, Capture, Content, Dockerfile, Evaluation, Files, Image, VariableName, WorkingTree};
use zirbana_docker::containers::temporary::IMAGES;
use zirbana_docker_tests::Service;
use zirbana_registry::{AuthConfig, Client};

use super::{Outcome, engine, loaded, repository, run, unique};

// --- [FIXTURES] ------------------------------------------------------------------------

async fn captured(checkout: &TempDir, recipe: &str, dockerfile: Dockerfile) -> Outcome<Capture> {
    fs_err::write(checkout.path().join(&dockerfile.path), recipe)?;
    let image = Image { content: Content::Dockerfile(dockerfile), .. };
    Ok(WorkingTree::read(checkout.path(), None).await?.capture(&image, async |_: Evaluation<'_>| Ok::<_, BuildError>(Vec::new())).await?)
}

// --- [TESTS] ---------------------------------------------------------------------------

#[tokio::test]
async fn a_dockerfile_reads_the_epoch_of_the_image_it_builds() -> Outcome<()> {
    let (docker, checkout) = (engine()?, TempDir::new()?);
    let recipe = format!("FROM {}\nUSER 0\nARG SOURCE_DATE_EPOCH\nRUN echo \"$SOURCE_DATE_EPOCH\" > /epoch\nENTRYPOINT [\"cat\"]\n", IMAGES.curl);
    let capture = captured(&checkout, &recipe, Dockerfile { path: "Dockerfile".into(), .. }).await?;
    let image = loaded(&docker, &capture, &repository()?).await.map_err(|failures| format!("{failures:?}"))?;
    assert_eq!(String::from_utf8(run(&image, &["/epoch"])?.stdout)?, "0\n", "epoch in {}", image.reference);
    Ok(())
}

#[tokio::test]
async fn a_dockerfile_mounts_a_secret_that_is_not_text() -> Outcome<()> {
    let (docker, checkout, folder, keystore) = (engine()?, TempDir::new()?, TempDir::new()?, vec![0xFE, 0xFF, 0x00, b'\n', 0x80]);
    let recipe = format!("FROM {} AS build\nUSER 0\nRUN --mount=type=secret,id=KEYSTORE,required=true cp /run/secrets/KEYSTORE /keystore\nFROM scratch\nCOPY --from=build /keystore .\n", IMAGES.curl);
    let name = "KEYSTORE".parse::<VariableName>()?;
    let capture = captured(&checkout, &recipe, Dockerfile { path: "Dockerfile".into(), secrets: [name.clone()].into(), .. }).await?;
    let (registry, builders) = (Client::new(AuthConfig::default()), [Builder::docker(&docker).await?]);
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
    let (registry, builders, folder) = (Client::new(AuthConfig::default()), [Builder::docker(&docker).await?], TempDir::new()?);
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
    assert_matches!(unknown, Err(BuildError::Solve { step: None, reason, .. }) if reason.contains("absent"));
    Ok(())
}

#[tokio::test]
async fn a_dockerfile_reads_the_folder_the_image_and_the_app_it_names_as_contexts_from_a_stored_capture() -> Outcome<()> {
    let (docker, checkout) = (engine()?, TempDir::new()?);
    for (path, text) in [("shared/greeting.txt", "hello\n"), ("shared/run.log", "noise\n"), ("shared/.dockerignore", "*.log\n"), ("site/index.html", "page\n")] {
        let file = checkout.path().join(path);
        fs_err::create_dir_all(file.parent().unwrap_or(&file))?;
        fs_err::write(file, text)?;
    }
    fs_err::create_dir(checkout.path().join("api"))?;
    let recipe = "FROM tools\nUSER 0\nCOPY --from=shared . /shared\nCOPY --from=site /public/index.html /site.html\nRUN ls /shared > /listing\nENTRYPOINT [\"cat\"]\n";
    let site = BuildContext::App { content: Box::new(Content::Files { folder: "site".into(), from: None }), generated: BTreeMap::new() };
    let contexts = [("shared", BuildContext::Folder("shared".into())), ("site", site), ("tools", BuildContext::Image(IMAGES.curl.clone()))].map(|(name, context)| (name.to_owned(), context));
    let capture = captured(&checkout, recipe, Dockerfile { path: "api/Dockerfile".into(), contexts: contexts.into(), .. }).await?;
    let (registry, apps, digest) = (Client::new(AuthConfig::default()), Reference::with_tag(Service::registry(None)?.address, "apps".to_owned(), String::new()), capture.digest());
    capture.publish(&registry, &apps).await?;
    drop((capture, checkout));
    let stored = Capture::find(&registry, &apps, &digest, &nev![docker.daemon().await?.platform], None).await?;
    let Some(Artifact::Capture(stored)) = stored else { return Err(format!("{stored:?} in place of the capture").into()) };
    assert_eq!(stored.digest(), digest);
    let image = loaded(&docker, &stored, &repository()?).await.map_err(|failures| format!("{failures:?}"))?;
    let printed = run(&image, &["/shared/greeting.txt", "/site.html", "/listing"])?;
    assert_eq!(String::from_utf8(printed.stdout)?, "hello\npage\ngreeting.txt\n");
    Ok(())
}
