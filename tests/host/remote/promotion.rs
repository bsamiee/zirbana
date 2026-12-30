use core::error::Error;
use std::collections::BTreeSet;
use std::process::Output;

use bollard::query_parameters::ListImagesOptions;
use serde_json::json;
use tokio::time::timeout;
use zirbana::reference::Address;
use zirbana_code_hosts_tests::committed;
use zirbana_docker_tests::Service;

use crate::support::deployment::{Deployment, WITHIN, internet};
use crate::support::machines::Machine;
use crate::support::{BUSYBOX, succeeded, unique};

// --- [FIXTURES] ------------------------------------------------------------------------

async fn digests(machine: &Machine, repository: &str) -> Result<BTreeSet<String>, Box<dyn Error>> {
    let listed = machine.docker.api().list_images(None::<ListImagesOptions>).await?;
    let named = listed.into_iter().flat_map(|image| image.repo_digests);
    Ok(named.filter_map(|name| Some(name.strip_prefix(repository)?.split_once('@')?.1.to_owned())).collect())
}

// --- [TESTS] ---------------------------------------------------------------------------

#[tokio::test]
async fn a_tested_release_reaches_production_with_the_same_image_and_the_settings_of_production() -> Result<(), Box<dyn Error>> {
    const SERVE: &str = "app:web/process:serve";
    let (shop, registry, [tested, live]) = (Deployment::on("promotion", ["staging", "web"]).await?, Service::registry(None)?, ["tested", "live"].map(unique));
    let ([staging, web], endpoint) = (&shop.machines, shop.network.join(&registry.container)?);
    let host = format!("{}:{}", endpoint.address, registry.port);
    let [source, target] = ["staging", "production"].map(|name| format!("{host}/{name}"));
    let app = json!({
        "id": "app:web",
        "source": { "dockerfile": { "path": "Dockerfile" } },
        "settings": { "page": tested },
        "processes": { "serve": { "keep": { "ready": { "tcp": 8080 }, "stop": { "signal": "KILL", "within": "1s" } } } }
    });
    let environments = json!([
        { "id": "environment:staging", "machines": [staging.declaration()], "registry": source, "place": [{ "workload": SERVE, "on": "machine:staging" }] },
        {
            "id": "environment:production", "machines": [web.declaration()], "registry": target, "place": [{ "workload": SERVE, "on": "machine:web", "replicas": 2 }],
            "overrides": [{ "app": "app:web", "settings": { "page": live } }]
        }
    ]);
    shop.define_in(&json!({ "registries": { host.as_str(): "http" }, "environments": environments }), &json!([app]), &json!({}))?;
    let recipe = format!("FROM {BUSYBOX}\nWORKDIR /www\nCOPY index.html .\nCMD [\"httpd\", \"-f\", \"-p\", \"8080\"]");
    let write = |page: &str| committed(shop.author.path(), &[("Dockerfile", &recipe), ("index.html", page)], &[]);
    let run = async |arguments: &[&str]| -> Result<Output, Box<dyn Error>> { Ok(timeout(WITHIN, shop.engine(arguments).envs(internet()).output()).await??) };
    write("released")?;
    succeeded(run(&["apply", "staging"]).await?)?;
    write("edited")?;

    let refused = run(&["promote", "production", "staging", "app:web"]).await?;
    let reason = String::from_utf8(refused.stderr)?;
    assert_eq!((refused.status.success(), reason.contains("production has no completed release of it")), (false, true), "{reason}");
    shop.saved(&["promote", "staging", "production"]).await?;
    assert_eq!(web.components().await?.len(), 0, "a saved plan releases nothing");
    succeeded(shop.replayed().await?)?;

    let copies = web.components().await?;
    let expected = [1, 2].map(|copy| format!("{SERVE}/replica:{copy}").parse::<Address>()).into_iter().collect::<Result<BTreeSet<_>, _>>()?;
    assert_eq!(copies.keys().cloned().collect::<BTreeSet<_>>(), expected, "as many copies as production declares");
    for copy in copies.values() {
        let variables = web.exec(&["docker", "exec", copy, "env"])?;
        let settings = [&tested, &live].map(|page| variables.contains(page.as_str()));
        assert_eq!((web.read(copy, "/www/index.html").await?.as_str(), settings), ("released", [false, true]), "the files that were tested, with the setting of production: {variables}");
    }
    let images = digests(web, &target).await?;
    assert_eq!((images.len(), &images), (1, &digests(staging, &source).await?), "production runs the image that staging runs, from a repository of its own");

    write("released")?;
    let ((), events) = web.changes(shop.converge()).await?;
    assert_eq!(events, Vec::<String>::new(), "an apply of the tested files has nothing left to do");
    Ok(())
}
