use zirbana_docker::endpoint::dialed;
use zirbana_document::application::source::Base;
use zirbana_image::recipe::{Build, Dockerfile};
use zirbana_ssh::exec::Privilege;

use crate::image::bases::{NODE, package, read, served, stated};
use crate::remote::ssh::machine;
use crate::support::container::run_image;
use crate::support::unique;

#[tokio::test]
async fn the_remote_daemon_builds_and_runs_the_app_from_the_controllers_git_snapshot() -> Result<(), Box<dyn core::error::Error>> {
    let machine = machine().await?;
    let docker = dialed(&machine)?;
    let proof = unique("node-resource");
    let module = format!("const proof = {proof:?};\n");
    let (tag, wanted, image) = Box::pin(served(&docker, "node", NODE, async |snapshot| {
        let base = Base::Node(package("./apps/portfolio"));
        let closure = read(&docker, &base, snapshot).await?;
        let recipe = Build::Base { base: &base, closure: &closure, file: Some(("apps/portfolio/zirbana/resources.js", &module)), served: None };
        Ok((Dockerfile::from(&recipe), recipe.inputs()))
    }))
    .await?;
    let inspected = async {
        let held = stated(&docker, &tag).await?;
        let native = machine.exec(["docker", "image", "inspect", "--format", "{{.Id}}", &tag], b"", Privilege::Login).await?;
        let ran = run_image(&docker, &tag, &["dist/server.js"]).await?;
        Ok::<_, Box<dyn core::error::Error>>((held, native, ran))
    }
    .await;
    let untagged = image.closed().await;
    let (held, native, (used, status, stdout, stderr)) = inspected?;
    untagged?;
    assert_eq!(used.as_bytes(), native.trim_ascii(), "Docker ran the image ID observed on the SSH host");
    assert_eq!(held, wanted, "the remote image records the scoped Git tree and reproducible creation time");
    assert_eq!((status, stdout.as_slice(), stderr.as_slice()), (0, format!("ui {proof}\n").as_bytes(), b"".as_slice()), "the app ran with its workspace dependency and this build's generated module");
    Ok(())
}
