use core::assert_matches;
use core::error::Error;
use std::io;
use std::path::Path;

use nonempty_collections::{NEVec, nev};
use oci_spec::image::{Arch, Digest, Os, Platform};
use tempfile::TempDir;
use zirbana_build::ecosystems::evaluation::Evaluation;
use zirbana_build::{Application, BuildError, Content, Ecosystem, Image, WorkingTree};
use zirbana_docker::DockerError;
use zirbana_registry::platforms;

// --- [VALUES] --------------------------------------------------------------------------

const PACKAGES: &str = "path+file:///repo/apps/tiler#0.1.0\n";

// --- [FIXTURES] ------------------------------------------------------------------------

fn write(checkout: &Path, files: &[(&str, &str)]) -> io::Result<()> {
    files.iter().try_for_each(|(path, text)| {
        let file = checkout.join(path);
        file.parent().map_or(Ok(()), fs_err::create_dir_all)?;
        fs_err::write(file, text)
    })
}

async fn captured(home: &Path, content: Content, platforms: NEVec<Platform>, printed: Option<&str>) -> Result<Digest, BuildError> {
    let working = WorkingTree::read(&home.join("snapshots"), &home.join("checkout")).await?;
    let evaluate = async |_: Evaluation<'_>| printed.map(|text| text.as_bytes().to_vec()).ok_or_else(|| BuildError::from(DockerError::Stopped { socket: "docker.sock".into() }));
    Ok(working.capture(&Image { content, platforms, .. }, evaluate).await?.definition().digest())
}

// --- [TESTS] ---------------------------------------------------------------------------

#[tokio::test]
async fn a_capture_changes_with_its_own_source_and_platforms_alone() -> Result<(), Box<dyn Error>> {
    let home = TempDir::new()?;
    let (home, checkout) = (home.path(), home.path().join("checkout"));
    let tiler = || Content::Application(Application { project: "studio".to_owned(), ecosystem: Ecosystem::Rust { folder: "apps/tiler".into(), binary: None }, .. });
    let site = || Content::Files { folder: "site".into(), from: None };
    let (offered, answered) = (platforms::new(Os::Linux, Arch::ARM64, None), platforms::new("linux".into(), "arm64".into(), None));
    write(
        &checkout,
        &[
            ("Cargo.toml", "[workspace]\nmembers = [\"apps/*\"]\nresolver = \"3\"\n"),
            ("Cargo.lock", "version = 4\n\n[[package]]\nname = \"tiler\"\nversion = \"0.1.0\"\n"),
            ("apps/tiler/Cargo.toml", "[package]\nname = \"tiler\"\nversion = \"0.1.0\"\nedition = \"2024\"\n"),
            ("apps/tiler/src/main.rs", "fn main() {}\n"),
            ("site/index.html", "<p>first</p>\n"),
        ],
    )?;
    let planned = captured(home, tiler(), nev![offered.clone(), offered.clone()], Some(PACKAGES)).await?;
    let served = captured(home, site(), nev![offered], None).await?;

    write(&checkout, &[("site/index.html", "<p>second</p>\n"), ("notes.txt", "elsewhere\n")])?;
    let resumed = captured(home, tiler(), nev![answered.clone()], Some(PACKAGES)).await?;
    assert_eq!(resumed, planned, "neither a change elsewhere nor the platform as Docker states it, once for each machine, changes the capture");
    assert_ne!(captured(home, site(), nev![answered.clone()], None).await?, served, "files are captured with no engine, and follow their own folder");
    assert_matches!(captured(home, tiler(), nev![answered.clone()], None).await, Err(BuildError::Docker(DockerError::Stopped { .. })), "a source with dependencies reports the engine it lacks");

    let moved = captured(home, tiler(), nev![platforms::new(Os::Linux, Arch::Amd64, None)], Some(PACKAGES)).await?;
    assert_ne!(moved, planned, "another target platform is another capture");
    write(&checkout, &[("apps/tiler/src/main.rs", "fn main() { println!(\"tiles\") }\n")])?;
    assert_ne!(captured(home, tiler(), nev![answered], Some(PACKAGES)).await?, planned, "the source of the app is part of its capture");
    Ok(())
}
