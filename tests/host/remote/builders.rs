use core::mem;
use std::collections::BTreeSet;
use std::sync::nonpoison::Mutex;

use itertools::Itertools;
use tokio::runtime::Runtime;
use zirbana_accounts_tests::Outcome;
use zirbana_code_hosts_tests::committed;
use zirbana_declarations::{Builder, Buildkit, Builds, MachineConnection, MachineReference, Visibility, app, digitalocean, dockerfile, external_zone, ingress, machine_pool, place, route};
use zirbana_deployment::plan::notes::Note;
use zirbana_docker_tests::{Call, buildkit, docker};

use super::builds::listening;
use super::scaling::{REGION, SIZE, price_list};
use crate::support::deployment::{Deployment, HOST};
use crate::support::fixtures::undisturbed;
use crate::support::suppliers::DigitalOcean;
use crate::support::{BUSYBOX, Invocation, unique};

// --- [VALUES] --------------------------------------------------------------------------

const PULL: &str = "/images/create";

// --- [OPERATIONS] ----------------------------------------------------------------------

fn supply(calls: &Mutex<Vec<Call>>) -> BTreeSet<String> {
    let paths = mem::take(&mut *calls.lock()).into_iter().filter_map(|call| if let Call::Other { path, .. } = call { Some(path) } else { None });
    paths.filter(|path| [PULL, "/build", "/session", "/grpc"].contains(&path.as_str()) || path.starts_with("/moby.buildkit.")).collect()
}

// --- [TESTS] ---------------------------------------------------------------------------

#[tokio::test]
async fn a_clean_runner_releases_through_a_new_builder_that_runs_only_the_changed_step_while_the_machine_serves_and_builds_nothing() -> Outcome {
    const PORT: u16 = 1234;
    let (shop, registry) = Deployment::start("built-apart").await?.with_shared_state().await?.with_registry()?;
    let ([web], [first, second], (address, placement)) = (&shop.machines, ["first", "second"].map(unique), shop.network.place());
    let empty_builder = || buildkit(&placement.each_ref().map(String::as_str), &[&format!("--addr=tcp://0.0.0.0:{PORT}")]);
    let builds = Builds::new().builders(Builder::buildkit(Buildkit::new(format!("tcp://{address}:{PORT}")))).cache(registry.repository("cache"));
    let site = app("web", dockerfile("Dockerfile").context("public")).processes("web", listening());
    shop.declare(&shop.backend().apps(&site).environments(shop.serving(&site, web).registry(registry.repository("apps")).builds(builds)))?;
    let recipe = format!(
        "FROM {BUSYBOX}
RUN head -c 16 /dev/urandom | base64 > /installed
COPY page.html /page
CMD mkdir -p /www && cat /page /installed > /www/index.html && exec httpd -f -p 8080 -h /www"
    );
    for (checkout, page) in [(&shop.root, &first), (&shop.runner, &second)] {
        committed(checkout.path(), &[("Dockerfile", &recipe), ("public/page.html", &format!("{page}\n"))], &[])?;
    }
    let served = async || -> Outcome<[String; 2]> {
        let answer = web.served(HOST).await?;
        answer.lines().map(str::to_owned).collect_array().ok_or_else(|| format!("the app answers with its page and what its build installed, and not {answer:?}").into())
    };

    let (_docker, calls) = web.record(Call::is_other)?;
    let former = empty_builder()?;
    shop.converge().await?;
    let [page, installed] = served().await?;
    assert_eq!((page, supply(&calls)), (first, BTreeSet::from([PULL.to_owned()])), "the machine pulls what the builder made");
    docker(&["rm", "--force", "--volumes", &former], "")?;
    empty_builder()?;
    let home = shop.path("clean");
    fs_err::create_dir(&home)?;
    let release = async { shop.elsewhere(&["apply", "production"]).env("HOME", &home).report().await?.whole() };
    undisturbed(async || -> Outcome { Ok(web.served(HOST).await.map(drop)?) }, release).await?;
    assert_eq!(served().await?, [second, installed], "the new page beside what the former builder installed");
    assert_eq!(supply(&calls), BTreeSet::from([PULL.to_owned()]), "the machine builds nothing while it serves");
    Ok(())
}

#[test]
fn a_deployment_rents_the_server_that_builds_and_gives_it_back_whether_or_not_its_build_succeeds() -> Outcome {
    let systems = Runtime::new()?;
    let (shop, registry) = systems.block_on(Deployment::start("built-on-order"))?.with_registry()?;
    let key = shop.credentials.get("ZIRBANA_MACHINE_WEB_KEY").cloned().ok_or("the machine has no login")?;
    let shop = &shop.with_credentials([("ZIRBANA_MACHINE_BUILDER_1_KEY", key.as_str())]);
    let supplier = &DigitalOcean::new(shop, 1, price_list);
    shop.supplied(supplier.clone(), "DIGITALOCEAN_TOKEN", async |_| {
        let ([web], page) = (&shop.machines, unique("page"));
        let droplet = digitalocean::droplet(SIZE).region(REGION).launch(digitalocean::Launch::new("debian-13-x64"));
        let pool = machine_pool("builder", droplet, 1).connection(MachineConnection::new().user("deploy"));
        let site = app("web", dockerfile("Dockerfile")).processes("web", listening());
        let production = shop.production().networks(shop.office_of([MachineReference::from(web), (&pool).into()])).zone(external_zone(HOST)).ingress(ingress(web));
        let production = production.routes(route(&site).visibility(Visibility::Private)).place(place(&site).on(web).replicas(2));
        shop.declare(&shop.backend().apps(&site).environments(production.registry(registry.repository("apps")).builds(Builds::new().builders(Builder::machine(&pool))).machine_pools(&pool)))?;
        let write = |step: &str| committed(shop.root.path(), &[("Dockerfile", &format!("FROM {BUSYBOX}\nRUN {step}\nCMD exec httpd -f -p 8080 -h /www\n"))], &[]);
        let applied = async || shop.apply().await.map_err(|error| format!("{error}\nThe supplier has {:?}", supplier.droplets()));

        write(&format!("mkdir /www && echo {page} > /www/index.html"))?;
        let plan = shop.review().await?;
        let ordered = Note::OrderedBuilder { pool: pool.address().parse()?, apps: [site.address().parse()?].into() };
        assert!(plan.notes.contains(&ordered), "the plan names the server that comes: {:?}", plan.notes);
        let (_docker, calls) = web.record(Call::is_other)?;
        applied().await?.whole()?;
        assert_eq!((web.served(HOST).await?.trim(), supply(&calls)), (page.as_str(), BTreeSet::from([PULL.to_owned()])), "the machine serves what the rented server built");
        assert!(supplier.droplets().is_empty(), "the server went back after the build");

        write("exit 3")?;
        let failed = applied().await?;
        assert!(failed.failures().iter().any(|failure| failure.contains("exited with status 3")), "{failed:?}");
        assert!(supplier.droplets().is_empty(), "the server went back after the build that failed");
        assert_eq!(web.served(HOST).await?.trim(), page, "the former page is served on");
        Ok(())
    })
}
