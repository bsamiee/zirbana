use std::io;

use zirbana_build::{Application, ImageContent, ImageDefinition};
use zirbana_docker::{Docker, Host};
use zirbana_ssh::commands::Privilege;

use crate::image::bases::{NODE, node, read, served, stated};
use crate::remote::ssh::machine;
use crate::support::container::run_image;
use crate::support::unique;

#[tokio::test]
async fn the_remote_daemon_builds_and_runs_the_app_from_the_controllers_git_snapshot() -> Result<(), Box<dyn core::error::Error>> {
    let machine = machine().await?;
    let docker = Docker::connect(Host::from(&machine))?;
    let proof = unique("node-resource");
    let module = format!("const proof = {proof:?};\n");
    let (tag, wanted, image) = Box::pin(served(&docker, "node", NODE, async |snapshot| {
        let application = Application::new("host-image".to_owned(), node("./apps/portfolio"));
        let inputs = read(&docker, &application, snapshot).await?;
        let content = ImageContent::Application { application: &application, inputs: &inputs, generated: Some(("apps/portfolio/zirbana/resources.js", &module)), served: None };
        Ok((ImageDefinition::try_from(&content)?, content.paths()))
    }))
    .await?;
    let inspected = async {
        let (observed, info, native) = tokio::join!(
            stated(&docker, &tag),
            docker.api().info(),
            machine.exec(["sh", "-c", r#"docker info --format '{{.ID}}' && docker image inspect --format '{{.Id}}' "$1""#, "sh", &tag], b"", Privilege::User),
        );
        let daemon = info?.id.filter(|id| !id.is_empty()).ok_or_else(|| io::Error::other("Docker omitted its daemon ID"))?;
        let native = String::from_utf8(native?)?;
        let ran = run_image(&docker, &tag, &["dist/server.js"]).await?;
        Ok::<_, Box<dyn core::error::Error>>((observed?, daemon, native, ran))
    }
    .await;
    let untagged = image.closed().await;
    let ((image_id, held), daemon, native, (used, status, stdout, stderr)) = inspected?;
    untagged?;
    assert_eq!(native.lines().collect::<Vec<_>>(), [daemon.as_str(), image_id.as_ref()], "the SSH user's Docker CLI reports the daemon and exact image reached through dial-stdio");
    assert_eq!(used, image_id.as_ref(), "the remote container used the inspected image");
    assert_eq!(held, wanted, "the remote image records the scoped Git tree and reproducible creation time");
    assert_eq!((status, stdout.as_slice(), stderr.as_slice()), (0, format!("ui {proof}\n").as_bytes(), b"".as_slice()), "the app ran with its workspace dependency and this build's generated module");
    Ok(())
}
