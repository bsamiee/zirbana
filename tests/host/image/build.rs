use core::assert_matches;
use std::collections::BTreeMap;
use std::io;
use std::path::Path;

use bollard::errors::Error;
use bollard::query_parameters::InspectImageOptions;
use oci_spec::image::{Digest, Sha256Digest};
use rstest::rstest;
use tempfile::TempDir;
use zirbana_docker::endpoint::observe_daemon;
use zirbana_image::error::ImageError;
use zirbana_image::recipe::{Build, Dockerfile};
use zirbana_image::repository::serve_repository;
use zirbana_image::snapshot::WorkingTree;
use zirbana_image::solve::{App, build, solve};

use crate::image::bases::Trial;
use crate::image::{commit, git, git_tree};
use crate::support::cleanup::Cleanup;
use crate::support::endpoint::local_docker;
use crate::support::unique;

#[tokio::test]
async fn an_image_depends_on_its_declared_inputs_across_checkout_revisions() -> Result<(), Box<dyn core::error::Error>> {
    let home = TempDir::new()?;
    let repository = home.path().join("source");
    let folder = "apps/docs/public";
    let served_file = repository.join(folder).join("index.html");
    let outside = repository.join("notes.txt");
    fs_err::tokio::create_dir_all(repository.join(folder)).await?;
    fs_err::tokio::write(&served_file, b"<p>original</p>\n").await?;
    fs_err::tokio::write(&outside, b"developer notes\n").await?;
    commit(&repository).await?;
    let revision = git(&repository, &["rev-parse", "HEAD"]).await?;
    let independent_index = home.path().join("git-index");
    let tree = git_tree(&repository, &independent_index, [folder]).await?;

    let docker = local_docker().await?;
    let platform = observe_daemon(&docker).await?.platform;
    let repository_name = unique("host-build");
    let [first, repeat, changed] = ["first", "repeat", "changed"].map(|tag| format!("{repository_name}:{tag}"));
    let cleanup = Cleanup::images(&docker, vec![first.clone(), repeat.clone(), changed.clone()]);
    let recipe = Build::Files { folder: Path::new(folder) };
    let dockerfile = Dockerfile::from(&recipe);
    let cache = home.path().join("snapshots");
    let build_tag = async |name: &str| {
        let taken = WorkingTree::capture(&cache, &repository).await?.scoped(recipe.inputs()).await?;
        let served = serve_repository(&taken).await?;
        let app = App { dockerfile: &dockerfile, builder: &platform, platform: &platform, snapshot: &taken, served: &served, env: &BTreeMap::new(), name };
        let exported = build(&docker, &app).await;
        served.close().await.map_err(io::Error::from)?;
        let exported = exported?;
        let inspected = docker.inspect_image(name, None::<InspectImageOptions>).await?;
        let labels = inspected.config.and_then(|config| config.labels).ok_or_else(|| io::Error::other(format!("Docker states no image labels for {name}")))?;
        let read_label = |key: &str| labels.get(key).cloned().ok_or_else(|| io::Error::other(format!("Docker states no {key} label for {name}")));
        let created = inspected.created.ok_or_else(|| io::Error::other(format!("Docker states no creation time for {name}")))?.parse::<jiff::Timestamp>().map_err(io::Error::other)?.as_second();
        Ok::<_, Trial>((
            exported,
            inspected.id.ok_or_else(|| io::Error::other(format!("Docker states no image ID for {name}")))?.parse::<Digest>().map_err(io::Error::other)?,
            read_label("zirbana.build")?.parse::<Sha256Digest>().map_err(io::Error::other)?,
            read_label("zirbana.tree")?,
            labels.get("org.opencontainers.image.revision").cloned(),
            created,
        ))
    };
    let outcomes = async {
        let original = build_tag(&first).await?;
        fs_err::tokio::write(&outside, b"new developer notes outside the declared source folder\n").await?;
        git(&repository, &["-c", "user.name=Trial", "-c", "user.email=trial@example.com", "commit", "-qam", "new notes"]).await?;
        let next_revision = git(&repository, &["rev-parse", "HEAD"]).await?;
        let repeated = build_tag(&repeat).await?;
        fs_err::tokio::write(&served_file, b"<p>modified</p>\n").await?;
        let changed_tree = git_tree(&repository, &independent_index, [folder]).await?;
        Ok::<_, Trial>((original, repeated, build_tag(&changed).await?, next_revision, changed_tree))
    }
    .await;
    cleanup.closed().await?;
    let (original, repeated, replacement, next_revision, changed_tree) = outcomes?;
    assert_ne!(revision, next_revision, "the control changes the project's Git revision");
    assert_eq!(original, repeated, "a commit outside the served folder preserves the tagged image and build identity");
    let epoch = jiff::Timestamp::UNIX_EPOCH.as_second();
    assert_eq!((original.3, original.4, original.5), (tree, None, epoch), "the first image records the scoped Git tree at the reproducible epoch");
    assert_eq!((replacement.3, replacement.4, replacement.5), (changed_tree, None, epoch), "the working-copy image records the new scoped Git tree and keeps the reproducible epoch");
    assert_ne!(replacement.2, original.2, "the build identity follows the changed input tree");
    assert_ne!(replacement.1, original.1, "Docker observes a different image for the change");
    assert_ne!(replacement.0, original.0, "BuildKit exports a different manifest for the change");
    Ok(())
}

const BUSYBOX: &str = "busybox@sha256:80e38f9a1b39188b8bdb28879178edb322a4402b081a9aedda1924609decd6f6";

#[rstest]
#[case::required_build_input("RUN --mount=type=secret,id=fixture-input,required=true true", "no active sessions", None)]
#[case::program_exit("RUN printf 'fixture refused the build\\n' >&2; exit 17", "exit code: 17", Some("fixture refused the build"))]
#[tokio::test]
async fn a_refused_build_preserves_buildkit_s_cause_and_publishes_no_tag(#[case] step: &str, #[case] cause: &str, #[case] diagnostic: Option<&str>) -> Result<(), Box<dyn core::error::Error>> {
    let name = unique("host-refused-build");
    let docker = local_docker().await?;
    let cleanup = Cleanup::images(&docker, vec![name.clone()]);
    let platform = observe_daemon(&docker).await?.platform;
    let dockerfile = Dockerfile { text: format!("FROM {BUSYBOX}\n{step}\n"), builder_images: Vec::new(), target_images: vec![BUSYBOX.parse()?] };
    let refused = solve(&docker, &dockerfile, &platform, &platform, [], &name).await;
    let named = docker.inspect_image(&name, None::<InspectImageOptions>).await.map(drop);
    cleanup.closed().await?;
    assert_matches!(
        &refused,
        Err(ImageError::Unsolved { name: wanted, output, source })
            if wanted == &name && source.message().contains(cause) && diagnostic.is_none_or(|wanted| output.as_ref() == wanted),
        "{step} must reach BuildKit and report {cause} and {diagnostic:?}"
    );
    assert_matches!(named, Err(Error::DockerResponseServerError { status_code: 404, .. }), "Docker must report the failed build's tag absent");
    Ok(())
}
