use core::assert_matches;
use std::collections::BTreeMap;
use std::fs::Permissions;
use std::io;
use std::os::unix::fs::PermissionsExt;
use std::path::Path;

use bollard::errors::Error;
use bollard::models::ContainerCreateBody;
use bollard::query_parameters::{ContainerArchiveInfoOptions, InspectImageOptions};
use nonempty_collections::nev;
use oci_spec::image::{ANNOTATION_REVISION, Digest};
use tempfile::TempDir;
use zirbana_build::{Application, BuildError, ImageBuild, ImageContent, ImageDefinition, Snapshot, WorkingTree, build};
use zirbana_docker::ImageStore;
use zirbana_docker::containers::temporary::Temporary;

use crate::image::bases::{LONE, Trial, fixture, node, read, write_fixture};
use crate::image::{commit, git, git_tree};
use crate::support::cleanup::Cleanup;
use crate::support::endpoint::local_docker;
use crate::support::unique;

#[tokio::test]
async fn an_image_depends_on_its_declared_inputs_across_checkout_revisions() -> Result<(), Box<dyn core::error::Error>> {
    let home = TempDir::new()?;
    let repository = home.path().join("source");
    let project = repository.join("apps/docs");
    let folder = project.join("public");
    let served_file = folder.join("index.html");
    let outside = project.join("notes.txt");
    let nested = folder.join("nested");
    fs_err::tokio::create_dir_all(&nested).await?;
    let many_bytes = (0_u32..32_785).flat_map(u32::to_le_bytes).collect::<Vec<_>>();
    let record = nested.join("records.bin");
    fs_err::tokio::write(&record, &many_bytes).await?;
    fs_err::tokio::set_permissions(&record, Permissions::from_mode(0o755)).await?;
    fs_err::tokio::symlink("index.html", folder.join("alias.html")).await?;
    let first_body = b"<p>original</p>\n";
    let changed_body = b"<p>modified</p>\n";
    fs_err::tokio::write(&served_file, first_body).await?;
    fs_err::tokio::write(&outside, b"developer notes\n").await?;
    commit(&repository).await?;
    let revision = git(&repository, &["rev-parse", "HEAD"]).await?;
    let independent_index = home.path().join("git-index");
    let selected = folder.strip_prefix(&repository)?;
    let tree = git_tree(&repository, &independent_index, [selected]).await?;

    let docker = local_docker().await?;
    let daemon = docker.daemon().await?;
    let platform = &daemon.platform;
    let repository_name = unique("host-build");
    let [first, repeat, changed] = ["first", "repeat", "changed"].map(|tag| format!("{repository_name}:{tag}"));
    let cleanup = Cleanup::images(&docker, vec![first.clone(), repeat.clone(), changed.clone()]);
    let content = ImageContent::Files { folder: folder.strip_prefix(&project)?, generated: None };
    let definition = ImageDefinition::try_from(&content)?;
    let cache = home.path().join("snapshots");
    let capture = async || WorkingTree::capture(&cache, &project).await?.scope(content.paths()).await.map_err(Trial::from);
    let build_tag = async |name: &str, source: &Snapshot, body: &[u8]| {
        let labels = BTreeMap::from([("fixture.tree".to_owned(), source.tree().to_string())]);
        let exported = build(&docker, &ImageBuild { name, definition: &definition, source, builder: platform, platform, labels: &labels }).await?;
        let inspected = docker.api().inspect_image(name, None::<InspectImageOptions>).await?;
        assert_eq!(
            (inspected.os, inspected.architecture),
            (Some(platform.os().to_string()), Some(platform.architecture().to_string())),
            "the tagged image for {name} runs on the requested Engine platform"
        );
        let manifest = inspected.descriptor.and_then(|descriptor| descriptor.digest);
        let expected = matches!(daemon.store, ImageStore::Containerd).then(|| exported.to_string());
        assert_eq!(manifest, expected, "{name} has the exported descriptor in Docker's containerd store");
        let labels = inspected.config.and_then(|config| config.labels).ok_or_else(|| io::Error::other(format!("Docker states no image labels for {name}")))?;
        let read_label = |key: &str| labels.get(key).cloned().ok_or_else(|| io::Error::other(format!("Docker states no {key} label for {name}")));
        let created = inspected.created.ok_or_else(|| io::Error::other(format!("Docker states no creation time for {name}")))?.parse::<jiff::Timestamp>().map_err(io::Error::other)?.as_second();
        let container = Temporary::create(&docker, ContainerCreateBody { image: Some(name.to_owned()), ..ContainerCreateBody::default() }, None).await?;
        let stat = async |path: &str| docker.api().get_container_archive_info(container.id(), Some(ContainerArchiveInfoOptions { path: path.to_owned() })).await;
        let files = tokio::join!(
            docker.read_file(container.id(), "/public/index.html", body.len()),
            docker.read_file(container.id(), "/public/nested/records.bin", many_bytes.len()),
            stat("/public/index.html"),
            stat("/public/nested/records.bin"),
            stat("/public/alias.html"),
            stat("/public/notes.txt"),
        );
        container.close().await?;
        let (document, record, plain, executable, link, excluded) = files;
        assert_eq!(document?.as_deref(), Some(body), "Docker exposes the original bytes of the captured input for {name}");
        let record = record?.ok_or_else(|| io::Error::other(format!("Docker omitted the binary input for {name}")))?;
        let first_difference = record.iter().zip(&many_bytes).position(|(received, expected)| received != expected);
        assert_eq!((record.len(), first_difference), (many_bytes.len(), None), "Docker exposes every part of the binary input for {name}");
        assert_eq!((plain?.file_mode & 0o777, executable?.file_mode & 0o777), (0o644, 0o755), "plain and executable modes survive the context transfer");
        assert_eq!(Path::new(&link?.link_target).file_name().and_then(|file| file.to_str()), Some("index.html"), "the link survives the context transfer");
        assert_matches!(excluded, Err(Error::DockerResponseServerError { status_code: 404, .. }), "the sibling outside the selected folder never reaches the image");
        Ok::<_, Trial>((
            exported,
            inspected.id.ok_or_else(|| io::Error::other(format!("Docker states no image ID for {name}")))?.parse::<Digest>().map_err(io::Error::other)?,
            definition.identity(source, platform, platform),
            read_label("fixture.tree")?,
            labels.get(ANNOTATION_REVISION).cloned(),
            created,
        ))
    };
    let outcomes = async {
        let captured = capture().await?;
        fs_err::tokio::write(&outside, b"new developer notes outside the declared source folder\n").await?;
        git(&repository, &["commit", "-qam", "new notes"]).await?;
        let next_revision = git(&repository, &["rev-parse", "HEAD"]).await?;
        let recaptured = capture().await?;
        fs_err::tokio::write(&served_file, changed_body).await?;
        let replacement = capture().await?;
        let changed_tree = git_tree(&repository, &independent_index, [selected]).await?;
        let original = build_tag(&first, &captured, first_body).await?;
        let repeated = build_tag(&repeat, &recaptured, first_body).await?;
        Ok::<_, Trial>((original, repeated, build_tag(&changed, &replacement, changed_body).await?, next_revision, changed_tree))
    }
    .await;
    let released = cleanup.closed().await;
    let (original, repeated, replacement, next_revision, changed_tree) = outcomes?;
    released?;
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

#[tokio::test]
async fn a_refused_build_preserves_buildkit_s_cause_and_publishes_no_tag() -> Result<(), Box<dyn core::error::Error>> {
    let (home, name) = (TempDir::new()?, unique("host-refused-build"));
    let repository = home.path().join("lone");
    write_fixture(&repository, &fixture("lone", LONE).await?).await?;
    commit(&repository).await?;
    let docker = local_docker().await?;
    let cleanup = Cleanup::images(&docker, vec![name.clone()]);
    let platform = docker.daemon().await?.platform;
    let working = WorkingTree::capture(&home.path().join("snapshots"), &repository).await?;
    let command = nev!["sh".to_owned(), "-c".to_owned(), "printf 'fixture refused the build\\n' >&2; exit 17".to_owned()];
    let application = Application { command: Some(command), project: "host-image".to_owned(), ecosystem: node("./"), .. };
    let inputs = read(&docker, &application, working.manifests().await?).await?;
    let content = ImageContent::Application { application: &application, inputs: &inputs, generated: None, served: None };
    let (definition, source) = (ImageDefinition::try_from(&content)?, working.scope(content.paths()).await?);
    let refused = build(&docker, &ImageBuild { name: &name, definition: &definition, source: &source, builder: &platform, platform: &platform, labels: &BTreeMap::new() }).await;
    let named = docker.api().inspect_image(&name, None::<InspectImageOptions>).await.map(drop);
    cleanup.closed().await?;
    assert_matches!(
        &refused,
        Err(BuildError::Solve { name: wanted, output, source })
            if wanted == &name && source.message().contains("exit code: 17") && output.as_ref() == "fixture refused the build",
        "the command's exit and its standard error reach the caller"
    );
    assert_matches!(named, Err(Error::DockerResponseServerError { status_code: 404, .. }), "Docker must report the failed build's tag absent");
    Ok(())
}
