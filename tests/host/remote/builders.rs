use core::mem;
use std::collections::BTreeSet;
use std::sync::{Arc, nonpoison::Mutex};

use hyper::Uri;
use itertools::Itertools;
use serde_json::{Value, json};
use tokio::{runtime::Runtime, time::timeout};
use zirbana_accounts_tests::Outcome;
use zirbana_code_hosts_tests::committed;
use zirbana_docker_tests::{Service, buildkit, docker};
use zirbana_faults::Failpoint;

use super::scaling::{REGION, SIZE, price_list};
use crate::support::checkout::with;
use crate::support::deployment::{Deployment, internet, undisturbed};
use crate::support::suppliers::DigitalOcean;
use crate::support::{BUSYBOX, Report, WITHIN, unique};

// --- [TYPES] ---------------------------------------------------------------------------

#[derive(Debug, PartialEq, Eq, PartialOrd, Ord)]
enum Work {
    Build,
    Pull,
}

impl Work {
    fn requested(uri: &Uri) -> Option<Self> {
        let (service, operation) = uri.path().rsplit_once('/')?;
        match operation {
            "build" | "session" | "grpc" => Some(Self::Build),
            "create" if service.ends_with("/images") => Some(Self::Pull),
            _ => service.starts_with("/moby.buildkit.").then_some(Self::Build),
        }
    }
}

// --- [TESTS] ---------------------------------------------------------------------------

#[tokio::test]
async fn a_clean_runner_releases_through_a_new_builder_that_runs_only_the_changed_step_while_the_machine_serves_and_builds_nothing() -> Outcome {
    const PORT: u16 = 1234;
    let shop = Deployment::start("built-apart").await?.with_shared_state().await?;
    let ([web], registry, [first, second]) = (&shop.machines, Service::registry(None)?, ["first", "second"].map(unique));
    let (stored, (address, placement)) = (shop.network.join(&registry.container)?, shop.network.place());
    let host = format!("{}:{}", stored.address, registry.port);
    let empty_builder = || buildkit(&placement.each_ref().map(String::as_str), &[&format!("--addr=tcp://0.0.0.0:{PORT}")]);
    let builds = json!({ "builders": [{ "buildkit": { "endpoint": format!("tcp://{address}:{PORT}") } }], "cache": format!("{host}/cache") });
    let serve = json!({ "port": 8080, "keep": { "ready": { "http": "/" }, "stop": { "signal": "KILL", "within": "1s" } } });
    let app = json!({ "id": "app:web", "source": { "dockerfile": { "path": "Dockerfile", "context": "public" } }, "processes": { "serve": serve } });
    let environment = with(shop.routed("app:web/process:serve"), &json!({ "registry": format!("{host}/apps"), "builds": builds }));
    shop.define_in(&json!({ "registries": { host.as_str(): "http" } }), &json!([app]), &environment)?;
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
        let answer = web.served("example.org").await?;
        answer.lines().map(str::to_owned).collect_array().ok_or_else(|| format!("the app answers with its page and what its build installed, and not {answer:?}").into())
    };
    let requests = Arc::new(Mutex::new(BTreeSet::new()));
    let requested = Arc::clone(&requests);
    let _docker = web.intercept(&Failpoint::off(), move |_, uri| {
        requested.lock().extend(Work::requested(uri));
        false
    })?;

    let former = empty_builder()?;
    shop.converge().await?;
    let [page, installed] = served().await?;
    assert_eq!((page, mem::take(&mut *requests.lock())), (first, BTreeSet::from([Work::Pull])), "the machine pulls what the builder made");

    docker(&["rm", "--force", "--volumes", &former], "")?;
    empty_builder()?;
    let home = shop.path("clean");
    fs_err::create_dir(&home)?;
    let release = async {
        let mut command = shop.elsewhere(&["apply", "--json", "production"]);
        Report::read(&timeout(WITHIN, command.env("HOME", &home).envs(internet()).output()).await??)?.whole()
    };
    undisturbed(async || -> Outcome { Ok(web.served("example.org").await.map(drop)?) }, release).await?;
    assert_eq!(served().await?, [second, installed], "the new page beside what the former builder installed");
    assert_eq!(*requests.lock(), BTreeSet::from([Work::Pull]), "the machine builds nothing while it serves");
    Ok(())
}

#[test]
fn a_deployment_rents_the_server_that_builds_and_gives_it_back_whether_or_not_its_build_succeeds() -> Outcome {
    const POOL: &str = "machine-pool:builder";
    let systems = Runtime::new()?;
    let mut shop = systems.block_on(Deployment::start("built-on-order"))?;
    let key = shop.credentials.get("ZIRBANA_MACHINE_WEB_KEY").cloned().ok_or("the machine has no login")?;
    shop.author.credentials.insert("ZIRBANA_MACHINE_BUILDER_1_KEY".to_owned(), key);
    let (shop, supplier, registry, page) = (&shop, &DigitalOcean::new(&shop, 1, price_list), Service::registry(None)?, unique("page"));
    let (stored, subnet) = (shop.network.join(&registry.container)?, shop.network.subnet().to_string());
    let host = format!("{}:{}", stored.address, registry.port);
    shop.supplied(supplier.clone(), "DIGITALOCEAN_TOKEN", async || {
        let [web] = &shop.machines;
        let serve = json!({ "port": 8080, "keep": { "ready": { "http": "/" }, "stop": { "signal": "KILL", "within": "1s" } } });
        let app = json!({ "id": "app:web", "source": { "dockerfile": { "path": "Dockerfile" } }, "processes": { "serve": serve } });
        let rented = json!({
            "registry": format!("{host}/apps"),
            "builds": { "builders": [{ "machine": POOL }] },
            "networks": [{ "id": "network:office", "blocks": [subnet], "subnets": [{ "cidr": subnet, "machines": ["machine:web", POOL] }] }],
            "machinePools": [{
                "id": POOL,
                "capacity": { "digitalocean.droplet": { "region": REGION, "size": SIZE, "launch": { "image": "debian-13-x64" } } },
                "max": 1,
                "connection": { "user": "deploy" }
            }]
        });
        shop.define_in(&json!({ "registries": { host.as_str(): "http" } }), &json!([app]), &with(shop.routed("app:web/process:serve"), &rented))?;
        let written = |step: &str| {
            let recipe = format!("FROM {BUSYBOX}\nRUN {step}\nCMD exec httpd -f -p 8080 -h /www\n");
            committed(shop.root.path(), &[("Dockerfile", &recipe)], &[])
        };
        let requests = Arc::new(Mutex::new(BTreeSet::new()));
        let requested = Arc::clone(&requests);
        let _docker = web.intercept(&Failpoint::off(), move |_, uri| {
            requested.lock().extend(Work::requested(uri));
            false
        })?;

        let applied = async || -> Outcome<Report> {
            match shop.apply().await {
                Err(error) => {
                    let known = shop.answer::<Value>(&["machine", "status", "production"]).await.map_or_else(|unread| unread.to_string(), |status| status.to_string());
                    Err(format!("{error}\nThe supplier has {:?}, and the engine recorded {known}", supplier.droplets()).into())
                }
                applied => applied,
            }
        };

        written(&format!("mkdir /www && echo {page} > /www/index.html"))?;
        let plan = shop.plan().await?;
        let expected = json!({ "kind": "orderedBuilder", "pool": POOL, "apps": ["app:web"] });
        assert!(plan.pointer("/notes").and_then(Value::as_array).is_some_and(|notes| notes.contains(&expected)), "the plan names the server that comes: {plan}");
        applied().await?.whole()?;
        assert_eq!((web.served("example.org").await?.trim(), &*requests.lock()), (page.as_str(), &BTreeSet::from([Work::Pull])), "the machine serves what the rented server built");
        assert!(supplier.droplets().is_empty(), "the server went back after the build");

        written("exit 3")?;
        let failed = applied().await?;
        assert!(failed.failures.iter().any(|failure| failure.contains("exited with status 3")), "{failed:?}");
        assert!(supplier.droplets().is_empty(), "the server went back after the build that failed");
        assert_eq!(web.served("example.org").await?.trim(), page, "the former page is served on");
        Ok(())
    })
}
