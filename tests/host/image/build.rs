use core::assert_matches;
use std::collections::BTreeMap;
use std::fs::Permissions;
use std::io;
use std::os::unix::fs::PermissionsExt;
use std::path::Path;

use bollard::errors::Error;
use bollard::models::ContainerCreateBody;
use bollard::query_parameters::{ContainerArchiveInfoOptions, CreateContainerOptions, InspectImageOptions};
use nonempty_collections::{NEVec, nev};
use oci_spec::distribution::Reference;
use oci_spec::image::{ANNOTATION_REVISION, Digest};
use tempfile::TempDir;
use zirbana_build::{Application, BuildError, Capture, Content, Image, WorkingTree};
use zirbana_deployment::ownership::NAMESPACE;
use zirbana_docker::Project;
use zirbana_docker_tests::Object;

use crate::image::bases::{LONE, Trial, evaluating, fixture, loaded, node, repository_named, write_fixture};
use crate::image::{commit, git, git_tree};
use crate::support::endpoint::local_docker;
use crate::support::{own, unique};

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
    fs_err::tokio::write(folder.join("revision"), unique("host-build")).await?;
    commit(&repository).await?;
    let revision = git(&repository, &["rev-parse", "HEAD"]).await?;
    let independent_index = home.path().join("git-index");
    let selected = folder.strip_prefix(&repository)?;
    let input_tree = async || {
        let whole = git_tree(&repository, &independent_index, [selected]).await?;
        git(&repository, &["rev-parse", &format!("{whole}:apps/docs")]).await
    };
    let tree = input_tree().await?;

    let docker = local_docker().await?;
    let daemon = docker.daemon().await?;
    let platform = &daemon.platform;
    let repository_name = unique("host-build");
    let [first, repeat, changed] = ["first", "repeat", "changed"].map(|kind| repository_named(&format!("{repository_name}-{kind}")));
    [&first, &repeat, &changed].into_iter().try_for_each(|images| own(&docker, &[Object::Image(images.repository())]))?;
    let content = Content::Files { folder: folder.strip_prefix(&project)?.to_owned(), from: None };
    let request = Image { content, platforms: NEVec::new(platform.clone()), labels: BTreeMap::from([("fixture.label".to_owned(), repository_name.clone())]), .. };
    let cache = home.path().join("snapshots");
    let capture = async || WorkingTree::read(&cache, &project).await?.capture(&request, async |_| Err(Trial::from(io::Error::other("a folder of files needs no evaluation")))).await;
    let build_tag = async |images: &Reference, captured: &Capture, body: &[u8]| {
        let tag = captured.definition().published_in(images).whole();
        let name = tag.as_str();
        let exported = loaded(&docker, captured, images).await?.digest;
        let inspected = docker.api().inspect_image(name, None::<InspectImageOptions>).await?;
        assert_eq!(
            (inspected.os, inspected.architecture),
            (Some(platform.os().to_string()), Some(platform.architecture().to_string())),
            "the tagged image for {name} runs on the requested Engine platform"
        );
        let manifest = inspected.descriptor.and_then(|descriptor| descriptor.digest);
        assert_eq!(manifest, Some(exported.to_string()), "{name} has the exported descriptor in Docker's containerd store");
        let stated = inspected.config.and_then(|config| config.labels).ok_or_else(|| io::Error::other(format!("Docker states no image labels for {name}")))?;
        let read_label = |key: &str| stated.get(key).cloned().ok_or_else(|| io::Error::other(format!("Docker states no {key} label for {name}")));
        let created = inspected.created.ok_or_else(|| io::Error::other(format!("Docker states no creation time for {name}")))?.parse::<jiff::Timestamp>().map_err(io::Error::other)?.as_second();
        let unstarted = ContainerCreateBody { image: Some(name.to_owned()), labels: Some(Project::helper(NAMESPACE).labels()), ..ContainerCreateBody::default() };
        let container = docker.api().create_container(None::<CreateContainerOptions>, unstarted).await?.id;
        let stat = async |path: &str| docker.api().get_container_archive_info(&container, Some(ContainerArchiveInfoOptions { path: path.to_owned() })).await;
        let files = tokio::join!(
            docker.read_file(&container, "/public/index.html", body.len()),
            docker.read_file(&container, "/public/nested/records.bin", many_bytes.len()),
            stat("/public/index.html"),
            stat("/public/nested/records.bin"),
            stat("/public/alias.html"),
            stat("/public/notes.txt"),
        );
        docker.remove(&container).await?;
        let (document, binary, plain, executable, link, excluded) = files;
        assert_eq!(document?.as_deref(), Some(body), "Docker exposes the original bytes of the captured input for {name}");
        let received = binary?.ok_or_else(|| io::Error::other(format!("Docker omitted the binary input for {name}")))?;
        let first_difference = received.iter().zip(&many_bytes).position(|(byte, wanted)| byte != wanted);
        assert_eq!((received.len(), first_difference), (many_bytes.len(), None), "Docker exposes every part of the binary input for {name}");
        assert_eq!((plain?.file_mode & 0o777, executable?.file_mode & 0o777), (0o644, 0o755), "plain and executable modes survive the context transfer");
        assert_eq!(Path::new(&link?.link_target).file_name().and_then(|file| file.to_str()), Some("index.html"), "the link survives the context transfer");
        assert_matches!(excluded, Err(Error::DockerResponseServerError { status_code: 404, .. }), "the sibling outside the selected folder never reaches the image");
        Ok::<_, Trial>((
            exported,
            inspected.id.ok_or_else(|| io::Error::other(format!("Docker states no image ID for {name}")))?.parse::<Digest>().map_err(io::Error::other)?,
            captured.definition().digest(),
            (captured.definition().tree.to_string(), read_label("fixture.label")?),
            stated.get(ANNOTATION_REVISION).cloned(),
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
        let changed_tree = input_tree().await?;
        let original = build_tag(&first, &captured, first_body).await?;
        let repeated = build_tag(&repeat, &recaptured, first_body).await?;
        Ok::<_, Trial>((original, repeated, build_tag(&changed, &replacement, changed_body).await?, next_revision, changed_tree))
    }
    .await;
    let (original, repeated, replacement, next_revision, changed_tree) = outcomes?;
    assert_ne!(revision, next_revision, "the control changes the project's Git revision");
    assert_eq!(original, repeated, "a commit outside the served folder preserves the tagged image and build identity");
    let epoch = jiff::Timestamp::UNIX_EPOCH.as_second();
    assert_eq!((original.3, original.4, original.5), ((tree, repository_name.clone()), None, epoch), "the first image records the scoped Git tree at the reproducible epoch");
    assert_eq!(
        (replacement.3, replacement.4, replacement.5),
        ((changed_tree, repository_name), None, epoch),
        "the working-copy image records the new scoped Git tree and keeps the reproducible epoch"
    );
    assert_ne!(replacement.2, original.2, "the build identity follows the changed input tree");
    assert_ne!(replacement.1, original.1, "Docker observes a different image for the change");
    assert_ne!(replacement.0, original.0, "BuildKit exports a different manifest for the change");
    Ok(())
}

#[tokio::test]
async fn a_refused_build_preserves_buildkit_s_cause_and_publishes_no_tag() -> Result<(), Box<dyn core::error::Error>> {
    let (home, images) = (TempDir::new()?, repository_named(&unique("host-refused-build")));
    let repository = home.path().join("lone");
    write_fixture(&repository, &fixture("lone", LONE).await?).await?;
    commit(&repository).await?;
    let docker = local_docker().await?;
    let daemon = docker.daemon().await?;
    let working = WorkingTree::read(&home.path().join("snapshots"), &repository).await?;
    let command = nev!["sh".to_owned(), "-c".to_owned(), "printf 'fixture refused the build\\n' >&2; exit 17".to_owned()];
    let application = Application { command: Some(command), project: "host-image".to_owned(), ecosystem: node("./"), .. };
    let request = Image { content: Content::Application(application), platforms: NEVec::new(daemon.platform.clone()), .. };
    let captured = working.capture(&request, evaluating(&docker, &daemon.platform)?).await?;
    let name = captured.definition().published_in(&images).whole();
    own(&docker, &[Object::Image(images.repository())])?;
    let refused = loaded(&docker, &captured, &images).await;
    let named = docker.api().inspect_image(&name, None::<InspectImageOptions>).await.map(drop);
    assert_matches!(
        refused.as_ref().map_err(NEVec::first),
        Err(BuildError::Solve { name: wanted, step: Some(step), output, source: cause })
            if wanted == &name && step.contains("fixture refused the build") && cause.message().contains("exit code: 17") && output.as_ref() == "fixture refused the build",
        "the command's exit and its standard error reach the caller"
    );
    assert_matches!(named, Err(Error::DockerResponseServerError { status_code: 404, .. }), "Docker must report the failed build's tag absent");
    Ok(())
}
