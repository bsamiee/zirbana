//! Slice S10 of `docs/research/phase-07-plan.md`, an app image reaching a machine through the tunnelled registry of `docs/DESIGN.md` section
//! 09.2, and trials 06 and 23 of `docs/ARCHITECTURE.md` section 09 over the drivers it composes: an image built here for the machine's platform
//! by slice S9's solve is pushed to the registry `zirbana_drivers::docker::registry` serves on this computer's Docker, and the machine's
//! Docker pulls it by its manifest digest at a loopback port the machine's SSH connection forwards back, moving each layer of an image it
//! never held, and runs it.
//!
//! The machine is the one `ssh_reaches_docker_on_a_machine` reaches, its variables set as that module states. The image is
//! `zirbana-trial-s10:proof`, of `busybox` and one file of text drawn for the run, under the repository `zirbana-trial-s10/proof`, and the container
//! that reads it on the machine is `zirbana-trial-s10-run`. The registry's container and volume, `zirbana.registry`, the registry's image, and
//! `busybox`'s go where the case made them. A Docker that lists `insecure-registries` without loopback pulls no plain HTTP from it, as Moby's
//! registry configuration states from 29.10.0 (`daemon/pkg/registry/config.go:142-153`), which the second case reads on `docker:29.10.0-dind`
//! run here as `zirbana-trial-s10-default` and `zirbana-trial-s10-insecure`, with no daemon setting of the machine changed.

use core::{assert_matches, iter};
use std::collections::{BTreeMap, BTreeSet};
use std::io;

use bollard::Docker;
use bollard::errors::Error;
use bollard::models::ContainerCreateBody;
use bollard::query_parameters::{CreateContainerOptions, ListImagesOptions, LogsOptions, RemoveContainerOptions, RemoveImageOptions, RemoveVolumeOptions};
use futures::TryStreamExt as _;
use rand::RngExt as _;
use rand::rand_core::UnwrapErr;
use rand::rngs::SysRng;
use tempfile::TempDir;
use tokio::io::AsyncWriteExt as _;
use tokio::time::Instant;
use zirbana_catalog::Digests;
use zirbana_drivers::docker::registry::{pushed, served};
use zirbana_drivers::docker::solve::{App, Reach, solved};
use zirbana_drivers::docker::{changed, daemon, dialed, reached};
use zirbana_drivers::git::{self, snapshot};
use zirbana_drivers::ssh::forwarded;
use zirbana_planner::docker::{Change, Untunnelled, tunnelled};
use zirbana_types::Name;

use crate::bases_build_an_app::ran;
use crate::ssh_reaches_docker_on_a_machine::machine;
use crate::support::{inner, socket};

type Failure = Box<dyn core::error::Error>;

const BACKEND: &str = "zirbana-trial-s10";
const RUN: &str = "zirbana-trial-s10-run";

/// Whether Docker holds what it answered of, its absence answered as 404.
fn held<T>(answer: Result<T, Error>) -> Result<bool, Error> {
    match answer {
        Ok(_) => Ok(true),
        Err(Error::DockerResponseServerError { status_code: 404, message: _ }) => Ok(false),
        Err(error) => Err(error),
    }
}

/// Removes, gone already or not, `RUN` and each image of `docker` whose name holds the trial's repository.
async fn removed(docker: &Docker) -> Result<(), Error> {
    held(docker.remove_container(RUN, Some(RemoveContainerOptions { force: true, ..RemoveContainerOptions::default() })).await)?;
    let images = docker.list_images(Some(ListImagesOptions { all: true, ..ListImagesOptions::default() })).await?;
    let ours = images.into_iter().filter(|image| iter::chain(&image.repo_tags, &image.repo_digests).any(|name| name.contains(&format!("{BACKEND}/"))));
    for image in ours {
        held(docker.remove_image(&image.id, Some(RemoveImageOptions { force: true, ..RemoveImageOptions::default() }), None).await)?;
    }
    Ok(())
}

#[tokio::test]
async fn an_image_built_here_runs_on_a_machine_that_pulled_it_by_digest_through_the_tunnel() -> Result<(), Failure> {
    /// `busybox` 1.37.0 on ECR Public by the index digest it served on 2026-11-25, which neither Docker held.
    const BASE: &str = "public.ecr.aws/docker/library/busybox:1.37.0@sha256:a7dbc319b1438115a207e11930dc4bb3e643dcb3ec0bdd694bb36cd8fad289ec";
    /// The image `zirbana_drivers::docker::registry::served` runs.
    const PIN: &str = "ghcr.io/distribution/distribution:3.1.2@sha256:d106962e6fe3fa69c178cec77eeeee5edb626b8df6535b7bd6b95e658a0a5ca9";
    const REGISTRY: &str = "zirbana.registry";
    const BUILT: &str = "zirbana-trial-s10:proof";
    let local = reached(&socket().await?)?;
    let kept = [held(local.inspect_container(REGISTRY, None).await)?, held(local.inspect_image(PIN).await)?, held(local.inspect_image(BASE).await)?];
    let proof = format!("{:032x}\n", UnwrapErr(SysRng).random::<u128>());
    let home = TempDir::new()?;
    fs_err::tokio::write(home.path().join("proof.txt"), &proof).await?;
    ran("git", home.path(), &["init", "--quiet"]).await?;
    ran("git", home.path(), &["add", "--all"]).await?;
    ran("git", home.path(), &["-c", "user.name=zirbana-trial", "-c", "user.email=trial@zirbana.invalid", "commit", "--quiet", "--message", "proof"]).await?;
    let taken = snapshot(home.path().to_owned(), Vec::new()).await?;
    let repository = git::served(&taken.repository).await?;
    let dockerfile = format!("FROM scratch AS src\nARG SOURCE\nADD ${{SOURCE}} /\nFROM {BASE}\nCOPY --from=src proof.txt /\n");
    let (backend, app) = (Name::try_new(BACKEND)?, Name::try_new("proof")?);
    let machine = machine().await?;
    let docker = dialed(&machine)?;
    removed(&docker).await?;
    let outcome = async {
        let machined = daemon(&docker).await?;
        let built =
            App { dockerfile: &dockerfile, bases: &BTreeSet::from([BASE]), platform: &machined.platform, snapshot: &taken, served: &repository, env: &BTreeMap::new(), rebuild: "0", name: BUILT };
        let id = solved(Reach::Socket(&socket().await?), &built).await?;
        let every = |failed| io::Error::other(format!("{failed:?}"));
        let registry = served(&local).await.map_err(every)?;
        let again = served(&local).await.map_err(every)?;
        let digests = pushed(&local, registry, &id, &backend, &app).await?;
        let repushed = pushed(&local, registry, &id, &backend, &app).await?;
        let port = u16::try_from(forwarded(&machine, 0, registry).await?)?;
        let image = tunnelled(&backend, &app, port, &digests, &machined)?;
        let present = held(docker.inspect_image(&image.name).await)?;
        let pulling = Instant::now();
        Box::pin(changed(&docker, Change::Pull(image.clone()))).await.map_err(every)?;
        let pulled = pulling.elapsed();
        let body = ContainerCreateBody { image: Some(image.name.clone()), cmd: Some(vec!["cat".to_owned(), "/proof.txt".to_owned()]), ..ContainerCreateBody::default() };
        docker.create_container(Some(CreateContainerOptions { name: Some(RUN.to_owned()), ..CreateContainerOptions::default() }), body).await?;
        docker.start_container(RUN, None).await?;
        docker.wait_container(RUN, None).try_collect::<Vec<_>>().await?;
        let said = docker.logs(RUN, Some(LogsOptions { stdout: true, ..LogsOptions::default() })).map_ok(|output| output.into_bytes().to_vec()).try_concat().await?;
        tokio::io::stdout().write_all(format!("a pull through the forward on port {port} took {pulled:?}\n").as_bytes()).await?;
        Ok::<_, Failure>((id, [registry, again], [digests, repushed], present, String::from_utf8(said)?))
    }
    .await;
    removed(&docker).await?;
    held(local.remove_image(BUILT, None::<RemoveImageOptions>, None).await)?;
    if !kept[0] {
        held(local.remove_container(REGISTRY, Some(RemoveContainerOptions { force: true, ..RemoveContainerOptions::default() })).await)?;
        held(local.remove_volume(REGISTRY, None::<RemoveVolumeOptions>).await)?;
    }
    for (image, held_before) in [(PIN, kept[1]), (BASE, kept[2])] {
        if !held_before {
            held(local.remove_image(image, None::<RemoveImageOptions>, None).await)?;
        }
    }
    let (id, [registry, again], [digests, repushed], present, said) = outcome?;
    assert_eq!(again, registry, "a registry running at the pin's image is served again at its address");
    assert_eq!(repushed, digests, "a second push of one image answers the digests of the first");
    assert_eq!(digests.manifest, id, "section 09.2: a push from the containerd image store keeps the manifest whose digest names the built image");
    assert!(!present, "the machine held no image of the digest its store names the app's image by before the pull, which moved each layer");
    assert_eq!(said, proof, "the container of the image the machine pulled from this computer's loopback read the file drawn for the run");
    Ok(())
}

#[tokio::test]
async fn a_docker_listing_insecure_registries_without_loopback_is_refused_where_one_listing_none_is_not() -> Result<(), Failure> {
    const DIND: &str = "docker:29.10.0-dind";
    let local = reached(&socket().await?)?;
    let (manifest, config) = ("sha256:1111111111111111111111111111111111111111111111111111111111111111", "sha256:2222222222222222222222222222222222222222222222222222222222222222");
    let digests = Digests { manifest: manifest.to_owned(), config: config.to_owned() };
    let unset = inner(&local, "zirbana-trial-s10-default", DIND, &[], async |docker: &Docker| daemon(docker).await).await??;
    let insecure = ["--insecure-registry", "zirbana-trial-s10.invalid:5000"];
    let listing = inner(&local, "zirbana-trial-s10-insecure", DIND, &insecure, async |docker: &Docker| daemon(docker).await).await??;
    let (backend, app) = (Name::try_new(BACKEND)?, Name::try_new("proof")?);
    let [unset, listed] = [unset, listing].map(|read| tunnelled(&backend, &app, 43901, &digests, &read).map(drop));
    assert_matches!(unset, Ok(()), "a Docker with no `insecure-registries` pulls plain HTTP from loopback");
    assert_matches!(listed, Err(Untunnelled), "a Docker listing another registry alone pulls over TLS from loopback, and its machine is refused");
    Ok(())
}
