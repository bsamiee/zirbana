use core::error::Error;

use zirbana_build::{Content, Ecosystem};
use zirbana_docker::{Docker, Host};

use crate::image::{application, built};
use crate::remote::ssh::machine;
use crate::support::container::run_image;
use crate::support::unique;

#[tokio::test]
async fn a_remote_engine_builds_and_runs_an_app_from_the_files_of_this_computer() -> Result<(), Box<dyn Error>> {
    let machine = machine().await?;
    let docker = Docker::connect(Host::from(&machine))?;
    let proof = unique("node-resource");
    let content = Content::Application(application(Ecosystem::Node { folder: "./apps/portfolio".into() }));
    let image = Box::pin(built(&docker, "node", content, &[("apps/portfolio/zirbana/resources.js", &format!("const proof = {proof:?};\n"))])).await?;
    let native = machine.exec(["docker", "image", "inspect", "--format", "{{.Id}}", &image.reference], tokio::io::empty()).await?;
    assert_eq!(String::from_utf8(native)?.trim(), image.digest.as_ref(), "the engine of the machine itself holds the image");
    let (_, status, stdout, _) = run_image(&docker, &image.reference, &["dist/server.js"]).await?;
    assert_eq!((status, String::from_utf8(stdout)?), (0, format!("ui {proof}\n")));
    Ok(())
}
