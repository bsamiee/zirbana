use core::assert_matches;
use std::collections::BTreeMap;
use std::io;
use std::path::Path;
use std::process::{Command, Output};

use nonempty_collections::{NEVec, nev};
use oci_spec::distribution::Reference;
use rstest::rstest;
use tempfile::TempDir;
use zirbana_build::{Application, Build, BuildError, Content, Destination, Development, DevelopmentStage, Dockerfile, Ecosystem, Image, Reaction, WorkingTree};
use zirbana_docker::{Docker, containers::temporary::IMAGES};
use zirbana_docker_tests::{docker as command, unique_name};
use zirbana_registry::{AuthConfig, Client, PinnedImage};

use super::{Outcome, application, checkout, engine, evaluating, loaded, repository};
use crate::shell;

// --- [FIXTURES] ------------------------------------------------------------------------

const APP: &str = "apps/portfolio";

fn app() -> Content { Content::Application(application(Ecosystem::Node { folder: APP.into(), .. })) }

async fn developed(docker: &Docker, folder: &Path, content: Content, reaction: Reaction, earlier: Option<&Development>) -> Outcome<Development> {
    let generated = match &content {
        Content::Application(Application { ecosystem, .. }) => {
            let (path, text) = match ecosystem {
                Ecosystem::Node { .. } => ("apps/portfolio/zirbana/resources.js".into(), "export default 37;\n"),
                Ecosystem::Python { folder } => (folder.join(folder.file_name().unwrap_or_default()).join("app_resources/__init__.py"), "proof = 37\n"),
                Ecosystem::Rust { .. } => ("apps/tiler/backend/mod.rs".into(), "pub const PROOF: u8 = 37;\n"),
                Ecosystem::Dotnet { .. } => ("apps/api/zirbana/Zirbana.g.cs".into(), "namespace Zirbana;\n\npublic static class Proof { public const int Value = 37; }\n"),
            };
            [(path.display().to_string(), text.to_owned())].into()
        }
        Content::Dockerfile(_) | Content::Files { .. } => <_>::default(),
    };
    let platform = docker.daemon().await?.platform;
    let image = Image { content, platforms: NEVec::new(platform.clone()), generated, .. };
    Ok(WorkingTree::read(folder, None).await?.develop(&image, reaction, earlier, evaluating(docker, &platform, BTreeMap::new())?).await?)
}

async fn started(docker: &Docker, development: &Development, image: &PinnedImage, repository: &Reference, archives: &Path, program: &[&str]) -> Outcome<Output> {
    let registry = Client::new(AuthConfig::default());
    let revision = development.revision(archives, &Build { registry: &registry, repository, destination: Destination::Engines(&nev![docker]), .. }).await?;
    let (name, digest) = (unique_name("zirbana-build-run")?, image.digest.to_string());
    command(&[["create", "--name", &name, &digest].as_slice(), program].concat(), "")?;
    let copied = Command::new("docker").args(["cp", "-", &format!("{name}:/")]).stdin(fs_err::File::open(revision.archive)?.into_file()).output()?;
    copied.status.success().ok_or_else(|| io::Error::other(String::from_utf8_lossy(&copied.stderr).into_owned()))?;
    Ok(Command::new("docker").args(["start", "--attach", &name]).output()?)
}

// --- [TESTS] ---------------------------------------------------------------------------

#[rstest]
#[case::pnpm("node")]
#[case::npm("npm")]
#[case::yarn("yarn")]
#[case::bun("bun")]
#[tokio::test]
async fn an_edited_library_reaches_the_app_in_the_image_that_was_there(#[case] fixture: &str) -> Outcome<()> {
    let (docker, home, archives, repository) = (engine()?, TempDir::new()?, TempDir::new()?, repository()?);
    shell(home.path(), r#"cp -R "$1/." ."#, &[&checkout(fixture).display().to_string()]).await?;
    let first = developed(&docker, home.path(), app(), Reaction::Restart, None).await?;
    let image = loaded(&docker, first.image(), &repository).await.map_err(|failures| format!("{failures:?}"))?;
    let run = async |development: &Development, program: &str| {
        let Output { status, stdout, stderr } = started(&docker, development, &image, &repository, archives.path(), &["node", program]).await?;
        Ok::<_, Box<dyn core::error::Error>>((status.code(), String::from_utf8(stdout)?, String::from_utf8(stderr)?))
    };
    assert_eq!(run(&first, "dist/server.js").await?, (Some(0), "ui 37\n".to_owned(), String::new()));

    fs_err::write(home.path().join("packages/ui/index.js"), "export default 'edited';\n")?;
    let second = developed(&docker, home.path(), app(), Reaction::Restart, Some(&first)).await?;
    assert_eq!(second.image().definition().digest(), first.image().definition().digest());
    assert_eq!(run(&second, "dist/server.js").await?, (Some(0), "edited 37\n".to_owned(), String::new()));
    let reloaded = developed(&docker, home.path(), app(), Reaction::Reload, None).await?;
    assert_eq!(run(&reloaded, "zirbana/server.js").await?, (Some(0), "edited 37\n".to_owned(), String::new()), "the sources themselves, as a reloader runs them");

    let manifest = home.path().join(APP).join("package.json");
    fs_err::write(&manifest, fs_err::read_to_string(&manifest)?.replace("cp -R zirbana/. dist", "exit 3"))?;
    let broken = developed(&docker, home.path(), app(), Reaction::Restart, Some(&second)).await?;
    assert_eq!(broken.image().definition().digest(), first.image().definition().digest(), "a script is no input of the install");
    let failure = run(&broken, "dist/server.js").await.err().ok_or("a build that fails")?.downcast::<BuildError>()?;
    assert_matches!(*failure, BuildError::Command { .. });
    assert_eq!(fs_err::read_dir(archives.path())?.count(), 3, "one archive for each revision that was built");
    Ok(())
}

#[rstest]
#[case::uv("services/apps/ingest", "services/packages/lib/lib/word.py", "lib 37 pluggy\n", &["ingest"], &["uv", "run", "ingest"], 1)]
#[case::poetry("poetry/shop", "geo/src/geo/__init__.py", "geo 37 pluggy\n", &["shop"], &["poetry", "run", "shop"], 1)]
#[case::pylock("pylock/shop", "geo/src/geo/__init__.py", "geo 37 pluggy\n", &["shop"], &["shop"], 1)]
#[case::hashed_requirements("requirements/shop", "requirements/shop/shop/word.py", "shop 37\n", &["python", "-m", "shop"], &["python", "-m", "shop"], 0)]
#[tokio::test]
async fn an_edited_python_library_reaches_the_app_that_was_installed_once(
    #[case] folder: &str,
    #[case] library: &str,
    #[case] printed: &str,
    #[case] program: &[&str],
    #[case] watcher: &[&str],
    #[case] installations: usize,
) -> Outcome<()> {
    let (docker, home, archives, repository) = (engine()?, TempDir::new()?, TempDir::new()?, repository()?);
    shell(home.path(), r#"cp -R "$1/." ."#, &[&checkout("python").display().to_string()]).await?;
    let (library, content) = (home.path().join(library), || Content::Application(application(Ecosystem::Python { folder: folder.into() })));
    let word = printed.split(' ').next().unwrap_or_default();
    let first = developed(&docker, home.path(), content(), Reaction::Restart, None).await?;
    let image = loaded(&docker, first.image(), &repository).await.map_err(|failures| format!("{failures:?}"))?;
    let run = async |development: &Development, program: &[&str]| {
        assert_eq!(development.image().definition().digest(), first.image().definition().digest());
        let Output { status, stdout, stderr } = started(&docker, development, &image, &repository, archives.path(), program).await?;
        Ok::<_, Box<dyn core::error::Error>>((status.code(), String::from_utf8(stdout)?, String::from_utf8(stderr)?))
    };
    assert_eq!(run(&first, program).await?, (Some(0), printed.to_owned(), String::new()), "with the group `dev` where the lockfile has one");

    fs_err::write(&library, fs_err::read_to_string(&library)?.replace(&format!("\"{word}\""), "\"edited\""))?;
    let second = developed(&docker, home.path(), content(), Reaction::Restart, Some(&first)).await?;
    let edited = (Some(0), printed.replace(word, "edited"), String::new());
    assert_eq!(run(&second, program).await?, edited);
    let reloading = developed(&docker, home.path(), content(), Reaction::Reload, None).await?;
    assert_eq!(run(&reloading, watcher).await?, edited, "through the package manager, which finds nothing to install");
    assert_eq!(fs_err::read_dir(archives.path())?.count(), 2 + installations, "one archive for each edit and one for what was installed");
    Ok(())
}

#[rstest]
#[case::rust("rust", Ecosystem::Rust { folder: "apps/tiler".into(), binary: None }, "crates/geo/lib.rs", "geo", &["tiler"], &["cargo", "run", "--offline"])]
#[case::dotnet_with_a_newer_sdk_in_the_catalog("dotnet", Ecosystem::Dotnet { project: "apps/api/Api.csproj".into() }, "libs/Shared/Word.cs", "shared", &["./Api"], &["dotnet", "run"])]
#[tokio::test]
async fn a_compiled_app_runs_each_edit_in_the_image_that_was_there_and_a_watcher_gets_the_sources(
    #[case] fixture: &str,
    #[case] ecosystem: Ecosystem,
    #[case] library: &str,
    #[case] word: &str,
    #[case] program: &[&str],
    #[case] watcher: &[&str],
) -> Outcome<()> {
    let (docker, home, archives, repository) = (engine()?, TempDir::new()?, TempDir::new()?, repository()?);
    shell(home.path(), r#"cp -R "$1/." ."#, &[&checkout(fixture).display().to_string()]).await?;
    let (library, content) = (home.path().join(library), || Content::Application(application(ecosystem.clone())));
    let original = fs_err::read_to_string(&library)?;
    let first = developed(&docker, home.path(), content(), Reaction::Restart, None).await?;
    let image = loaded(&docker, first.image(), &repository).await.map_err(|failures| format!("{failures:?}"))?;
    let run = async |development: &Development| {
        assert_eq!(development.image().definition().digest(), first.image().definition().digest());
        let Output { status, stdout, stderr } = started(&docker, development, &image, &repository, archives.path(), program).await?;
        Ok::<_, Box<dyn core::error::Error>>((status.code(), String::from_utf8(stdout)?, String::from_utf8(stderr)?))
    };
    assert_eq!(run(&first).await?, (Some(0), format!("{word} 37\n"), String::new()));

    fs_err::write(&library, original.replace(word, "edited"))?;
    let second = developed(&docker, home.path(), content(), Reaction::Restart, Some(&first)).await?;
    assert_eq!(run(&second).await?, (Some(0), "edited 37\n".to_owned(), String::new()));

    fs_err::write(&library, format!("{original}}}"))?;
    let broken = developed(&docker, home.path(), content(), Reaction::Restart, Some(&second)).await?;
    let failure = run(&broken).await.err().ok_or("a compile that fails")?.downcast::<BuildError>()?;
    let file = library.file_name().and_then(|name| name.to_str()).ok_or("a file name")?;
    assert_matches!(&*failure, BuildError::Command { output, .. } if output.contains(file), "the compiler names the file");

    fs_err::write(&library, format!("{original}\n"))?;
    let restored = developed(&docker, home.path(), content(), Reaction::Restart, Some(&broken)).await?;
    assert_eq!(run(&restored).await?, (Some(0), format!("{word} 37\n"), String::new()), "no output of the edits in between is left");

    let reloading = developed(&docker, home.path(), content(), Reaction::Reload, None).await?;
    let toolchain = loaded(&docker, reloading.image(), &repository).await.map_err(|failures| format!("{failures:?}"))?;
    let Output { status, stdout, .. } = started(&docker, &reloading, &toolchain, &repository, archives.path(), watcher).await?;
    assert_eq!((status.code(), String::from_utf8(stdout)?), (Some(0), format!("{word} 37\n")));
    Ok(())
}

#[tokio::test]
async fn a_dockerfile_that_copies_a_synchronized_folder_builds_without_its_files_and_runs_with_them() -> Outcome<()> {
    let (docker, home, archives, repository) = (engine()?, TempDir::new()?, TempDir::new()?, repository()?);
    let recipe = format!("FROM {}\nUSER 0\nCOPY src /srv/src\nCOPY words.txt /srv/words.txt\nRUN ls -A /srv/src > /built\nENTRYPOINT [\"cat\"]\n", IMAGES.curl);
    shell(home.path(), r#"mkdir src; echo first > src/page.txt; echo words > words.txt; printf '%s' "$1" > Dockerfile"#, &[&recipe]).await?;
    let sync = [("src", "/srv/src"), ("words.txt", "/srv/words.txt")].map(|(source, place)| (source.into(), place.to_owned()));
    let stage = DevelopmentStage { sync: sync.into(), .. };
    let content = || Content::Dockerfile(Dockerfile { path: "Dockerfile".into(), develop: Some(stage.clone()), .. });
    let first = developed(&docker, home.path(), content(), Reaction::Restart, None).await?;
    let image = loaded(&docker, first.image(), &repository).await.map_err(|failures| format!("{failures:?}"))?;
    fs_err::write(home.path().join("src/page.txt"), "second\n")?;
    let second = developed(&docker, home.path(), content(), Reaction::Restart, Some(&first)).await?;
    assert_eq!(second.image().definition().digest(), first.image().definition().digest());
    let printed = started(&docker, &second, &image, &repository, archives.path(), &["/built", "/srv/src/page.txt", "/srv/words.txt"]).await?;
    assert_eq!((String::from_utf8(printed.stdout)?, String::from_utf8(printed.stderr)?), ("second\nwords\n".to_owned(), String::new()));
    Ok(())
}
