use bollard::models::ContainerCreateBody;
use bollard::query_parameters::{CreateContainerOptions, LogsOptions};
use futures::TryStreamExt;
use zirbana_docker::{Project, dialed, labels};
use zirbana_document::Base;
use zirbana_image::{Build, Dockerfile};

use crate::image::bases::{NODE, package, paths, read, served, stated};
use crate::remote::ssh::machine;
use crate::support::{Cleanup, unique};

#[tokio::test]
async fn an_app_builds_on_a_machine_s_docker_from_this_computer_s_snapshot_through_a_forward_of_its_port() -> Result<(), Box<dyn core::error::Error>> {
    let run = unique("host-remote-build");
    let machine = machine().await?;
    let docker = dialed(&machine)?;
    let (tag, wanted, image) = Box::pin(served(&docker, "node", NODE, async |snapshot| {
        let base = Base::Node(package("./apps/portfolio"));
        let read = read(&docker, &base, snapshot).await?;
        Ok((Dockerfile::from(&Build::Base { base: &base, closure: &read, file: Some(("apps/portfolio/zirbana/resources.js", "const proof = 1;\n")), served: None }), paths(&read)))
    }))
    .await?;
    let cleanup = Cleanup::containers(&docker, vec![run.clone()]);
    let ran = async {
        let held = stated(&docker, &tag).await?;
        let trial = Project::Fixture { label: run.parse()?, home: None, scope: None };
        let body = ContainerCreateBody { image: Some(tag.clone()), cmd: Some(vec!["dist/server.js".to_owned()]), labels: Some(labels(&trial)), ..ContainerCreateBody::default() };
        docker.create_container(Some(CreateContainerOptions { name: Some(run.clone()), ..CreateContainerOptions::default() }), body).await?;
        docker.start_container(&run, None).await?;
        docker.wait_container(&run, None).try_collect::<Vec<_>>().await?;
        let said = docker.logs(&run, Some(LogsOptions { stdout: true, ..LogsOptions::default() })).map_ok(|output| output.into_bytes().to_vec()).try_concat().await?;
        Ok::<_, Box<dyn core::error::Error>>((held, String::from_utf8(said)?))
    }
    .await;
    let cleaned = cleanup.closed().await;
    let untagged = image.closed().await;
    let (held, said) = ran?;
    cleaned?;
    untagged?;
    assert_eq!(held, wanted, "on Linux, the machine's image holds the id its solve answered and the engine's labels");
    assert_eq!(said, "ui 1\n", "the image the machine's daemon built runs its app there");
    Ok(())
}
