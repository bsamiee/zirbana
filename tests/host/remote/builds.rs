use core::assert_matches;
use core::error::Error;
use core::num::NonZero;
use std::collections::{BTreeMap, BTreeSet};
use std::io;
use std::path::PathBuf;

use base64::Engine;
use base64::prelude::BASE64_STANDARD;
use bollard::query_parameters::ListImagesOptions;
use fs_err::os::unix::fs::symlink;
use serde::Deserialize;
use serde_json::{Value, json};
use sysexits::ExitCode;
use tokio::process::Command;
use tokio::time::timeout;
use walkdir::WalkDir;
use zirbana::literal;
use zirbana::reference::{Address, Segment};
use zirbana_code_hosts_tests::committed;
use zirbana_docker_tests::Service;
use zirbana_state::Scope;
use zirbana_state_tests::holder;

use crate::support::checkout::with;
use crate::support::deployment::{Deployment, WITHIN, internet};
use crate::support::machines::private_url;
use crate::support::{BUSYBOX, Report, succeeded, unique};

// --- [TYPES] ---------------------------------------------------------------------------

#[derive(Deserialize)]
struct Cleanup {
    repositories: Vec<Repository>,
    obstacles: Vec<Value>,
}

#[derive(Deserialize)]
struct Repository {
    needed: Vec<Needed>,
    unneeded: BTreeMap<String, Vec<String>>,
    removed: BTreeSet<String>,
}

#[derive(Deserialize)]
struct Needed {
    image: String,
}

// --- [TESTS] ---------------------------------------------------------------------------

#[tokio::test]
async fn a_runner_without_the_source_releases_a_saved_build_and_returns_to_it_once_the_machine_lost_its_image() -> Result<(), Box<dyn Error>> {
    let (shop, registry, page) = (Deployment::start("build-registry").await?, Service::registry(None)?, unique("page"));
    let ([web], endpoint) = (&shop.machines, shop.network.join(&registry.container)?);
    let host = format!("{}:{}", endpoint.address, registry.port);
    let serve = json!({ "entry": ["node", "src/server.ts"], "port": 8080, "keep": { "ready": { "http": "/" }, "stop": { "signal": "KILL", "within": "1s" } } });
    let app = json!({ "id": "app:web", "source": { "node": { "path": "web" } }, "settings": { "page": page }, "processes": { "serve": serve } });
    let environment = with(shop.routed("app:web/process:serve"), &json!({ "registry": format!("{host}/apps") }));
    shop.define_in(&json!({ "registries": { host.as_str(): "http" } }), &json!([app]), &environment)?;
    let edited = |word: &str| {
        let server = format!(
            r#"import {{ createServer }} from "node:http";
import {{ resources }} from "./zirbana/resources.ts";
createServer((_, response) => response.end("{word} " + resources().page)).listen(8080);"#
        );
        committed(shop.author.path(), &[("web/src/server.ts", &server)], &[])
    };
    let project = [
        (".gitignore", "node_modules/\n"),
        ("web/package.json", r#"{ "name": "web", "type": "module" }"#),
        ("web/package-lock.json", r#"{ "lockfileVersion": 3, "packages": { "": { "name": "web" } } }"#),
        ("web/tsconfig.json", r#"{ "compilerOptions": { "rootDir": "src" }, "include": ["src"] }"#),
    ];
    committed(shop.author.path(), &project, &[])?;
    fs_err::create_dir(shop.author.path().join("web/node_modules"))?;
    symlink(concat!(env!("CARGO_MANIFEST_DIR"), "/../node_modules/typescript"), shop.author.path().join("web/node_modules/typescript"))?;

    edited("first")?;
    shop.saved(&["plan", "production"]).await?;
    succeeded(shop.replayed().await?)?;
    assert_eq!(web.served("example.org").await?, format!("first {page}"));

    edited("second")?;
    shop.converge().await?;
    assert_eq!(web.served("example.org").await?, format!("second {page}"));
    let images = async || -> Result<BTreeSet<String>, Box<dyn Error>> {
        let listed = web.docker.api().list_images(None::<ListImagesOptions>).await?;
        Ok(listed.into_iter().flat_map(|image| image.repo_digests).filter(|digest| digest.starts_with(&host)).collect())
    };
    let released = images().await?;
    web.exec(&["docker", "container", "prune", "--force"])?;
    web.docker.prune_images(|image, _| !image.digests.iter().any(|digest| digest.starts_with(&host)), NonZero::<usize>::MIN).await.map_err(|failures| format!("{failures:?}"))?;
    let lost = &released - &images().await?;
    let running = web.docker.running_containers().await?.into_iter().map(|held| (held.names, held.image, held.status)).collect::<Vec<_>>();
    assert_eq!(lost.len(), 1, "the machine loses the image of the former release alone once its stopped copies are pruned: {lost:?} of {released:?}, while these run: {running:?}");
    succeeded(timeout(WITHIN, shop.elsewhere(&["rollback", "production", "--apply"]).envs(internet()).output()).await??)?;
    assert_eq!(web.served("example.org").await?, format!("first {page}"));
    succeeded(timeout(WITHIN, shop.engine(&["destroy", "production", "--workloads", "--apply"]).envs(internet()).output()).await??)?;
    assert_eq!(images().await?, BTreeSet::new(), "the images of a registry leave the machine with the app that ran them");
    Ok(())
}

#[tokio::test]
async fn a_runner_without_a_registry_builds_only_what_was_reviewed_and_the_machine_keeps_that_image_for_a_rollback() -> Result<(), Box<dyn Error>> {
    let (shop, page, footer) = (Deployment::start("build-capture").await?, unique("page"), unique("footer"));
    let [web] = &shop.machines;
    let (mount, entry) = ("SITE_PACKAGE", "PACKAGE_ARCHIVE");
    let mounted = format!("/run/secrets/{mount}");
    let app = json!({
        "id": "app:web",
        "source": { "dockerfile": {
            "path": "Dockerfile", "context": "public",
            "env": { "ORIGIN": { "output": { "from": "route:example.org", "field": "url" } } }, "secrets": { mount: { "base64": { "value": { "secret": { "name": entry } } } } }
        } },
        "processes": { "serve": { "port": 8080, "keep": { "ready": { "http": "/" }, "stop": { "signal": "KILL", "within": "1s" } } } }
    });
    shop.define(&json!([app]), &shop.routed("app:web/process:serve"))?;
    let recipe = format!(
        r#"FROM {BUSYBOX}
WORKDIR /www
COPY index.html .
RUN --mount=type=secret,id={mount},required=true tar -xOf {mounted} footer >> index.html
ARG ORIGIN
RUN printf %s "$ORIGIN" >> index.html
CMD ["httpd", "-f", "-p", "8080"]"#
    );
    committed(shop.author.path(), &[("Dockerfile", &recipe), ("public/index.html", &page)], &[])?;
    committed(shop.runner.path(), &[("Dockerfile", &recipe), ("public/index.html", "another page")], &[])?;
    let mut archive = tar::Builder::new(Vec::new());
    let mut header = tar::Header::new_gnu();
    header.set_size(footer.len().try_into()?);
    archive.append_data(&mut header, "footer", footer.as_bytes())?;
    let archive = archive.into_inner()?;
    let package = BASE64_STANDARD.encode(&archive);
    let plan = shop.path("plan.json").display().to_string();
    let run = async |mut command: Command| -> Result<_, Box<dyn Error>> { Ok(timeout(WITHIN, command.envs(internet()).env(entry, &package).output()).await??) };
    let replay = || run(shop.elsewhere(&["apply", "--json", "--plan", &plan]));

    let saved = run(shop.engine(&["plan", "production", "--out", &plan])).await?;
    saved.status.exit_ok().map_err(|error| format!("{error}: {}", String::from_utf8_lossy(&saved.stderr)))?;
    let (refused, changes) = web.changes(replay()).await?;
    assert_eq!((ExitCode::try_from(refused.status), changes), (Ok(ExitCode::TempFail), Vec::new()), "the plan is about another source: {}", String::from_utf8_lossy(&refused.stderr));

    committed(shop.runner.path(), &[("public/index.html", &page)], &[])?;
    let applied = replay().await?;
    Report::read(&applied)?.whole()?;
    let built = format!("{page}{footer}{}", private_url("example.org", ""));
    assert_eq!(web.served("example.org").await?, built);
    let components = web.components().await?;
    let container = components.get(&"app:web/process:serve/replica:1".parse::<Address>()?).ok_or_else(|| format!("no copy of the app runs: {components:?}"))?;
    assert_matches!(web.docker.file_status(container, &mounted).await?, None);
    let image = web.docker.image_of(container).await?.config.ok_or("the image has no configuration")?;
    let holds = |bytes: &[u8], secret: &[u8]| bytes.windows(secret.len()).any(|window| window == secret);
    let holds_package = |bytes: &[u8]| holds(bytes, package.as_bytes()) || holds(bytes, &archive);
    let left = WalkDir::new(shop.path("")).into_iter().map(|entry| {
        let entry = entry?;
        let is_exposed = entry.file_type().is_file() && holds_package(&fs_err::read(entry.path())?);
        io::Result::Ok(is_exposed.then(|| entry.into_path()))
    });
    assert_eq!(left.filter_map(Result::transpose).collect::<io::Result<Vec<_>>>()?, Vec::<PathBuf>::new(), "files the runner is left with that hold the package, as it was given or decoded");
    let printed = [&saved, &refused, &applied].into_iter().flat_map(|output| [&output.stdout, &output.stderr]);
    assert!(
        !printed.chain([&serde_json::to_vec(&image)?, &fs_err::read(&plan)?]).any(|bytes| holds_package(bytes) || holds(bytes, footer.as_bytes())),
        "the plan, the image or an output holds the package or what is in it"
    );

    let next = unique("page");
    committed(shop.author.path(), &[("public/index.html", &next)], &[])?;
    Report::read(&run(shop.engine(&["apply", "--json", "production"])).await?)?.whole()?;
    assert_eq!(web.served("example.org").await?, format!("{next}{footer}{}", private_url("example.org", "")));
    succeeded(run(shop.engine(&["rollback", "production", "--apply"])).await?)?;
    assert_eq!(web.served("example.org").await?, built);
    Ok(())
}

#[tokio::test]
async fn a_cleanup_leaves_what_a_release_a_rollback_a_saved_plan_and_a_builder_need_and_removes_nothing_during_a_deployment() -> Result<(), Box<dyn Error>> {
    let shop = Deployment::start("build-images").await?.with_shared_state().await?;
    let ([web], registry) = (&shop.machines, Service::registry(None)?);
    let endpoint = shop.network.join(&registry.container)?;
    let host = format!("{}:{}", endpoint.address, registry.port);
    let serve = json!({ "port": 8080, "keep": { "ready": { "http": "/" }, "stop": { "signal": "KILL", "within": "1s" } } });
    let app = json!({ "id": "app:web", "source": { "dockerfile": { "path": "Dockerfile" } }, "processes": { "serve": serve } });
    let define = |builds: &Value| {
        let environment = with(shop.routed("app:web/process:serve"), &json!({ "registry": format!("{host}/apps"), "builds": builds }));
        shop.define_in(&json!({ "registries": { host.as_str(): "http" } }), &json!([app]), &environment)
    };
    define(&json!({}))?;
    let recipe = format!("FROM {BUSYBOX}\nWORKDIR /www\nCOPY index.html .\nCMD [\"httpd\", \"-f\", \"-p\", \"8080\"]");
    let write = |page: &str| committed(shop.author.path(), &[("Dockerfile", &recipe), ("index.html", page)], &[]);
    let cleaned = async |arguments: &[&str]| -> Result<(bool, Cleanup, Repository), Box<dyn Error>> {
        let output = timeout(WITHIN, shop.engine(&[&["images", "--json"], arguments].concat()).envs(internet()).output()).await??;
        let mut report = zirbana::decoding::read::<Cleanup>(&output.stdout).map_err(|error| format!("{error}: {output:?}"))?;
        let repository = report.repositories.pop().ok_or_else(|| format!("no repository is listed: {output:?}"))?;
        Ok((output.status.success(), report, repository))
    };

    for page in ["first", "second"] {
        write(page)?;
        shop.converge().await?;
    }
    write("planned")?;
    shop.saved(&["plan", "production"]).await?;
    let (is_complete, report, repository) = cleaned(&["--apply"]).await?;
    assert_eq!((is_complete, report.obstacles.len(), &repository.unneeded), (true, 0, &BTreeMap::new()), "the release, the one before it and the saved plan need all there is");

    succeeded(shop.replayed().await?)?;
    assert_eq!(web.served("example.org").await?, "planned", "a runner without the files builds from what the cleanup left");
    let needed = |repository: &Repository| repository.needed.iter().map(|needed| needed.image.clone()).collect::<BTreeSet<_>>();
    let (_, _, listed) = cleaned(&[]).await?;
    let unneeded = listed.unneeded.keys().cloned().collect::<BTreeSet<_>>();
    assert_eq!((needed(&listed).len(), unneeded.is_empty(), &listed.removed), (2, false, &BTreeSet::new()), "the first release lost its last reason");

    let deployment = shop.store().open(&literal!(Name, "production"), Scope::everything().except([Segment::Operation]), &holder("apply")).await?;
    let (is_complete, report, blocked) = cleaned(&["--apply"]).await?;
    deployment.release().await?;
    assert_eq!((is_complete, report.obstacles.len(), &blocked.removed), (false, 1, &BTreeSet::new()), "a deployment can name images that no state has yet");

    let (is_complete, _, removed) = cleaned(&["--apply"]).await?;
    assert_eq!((is_complete, &removed.removed), (true, &unneeded));
    let (_, _, left) = cleaned(&[]).await?;
    assert_eq!((left.unneeded.is_empty(), needed(&left)), (true, needed(&listed)));
    succeeded(timeout(WITHIN, shop.elsewhere(&["rollback", "production", "--apply"]).envs(internet()).output()).await??)?;
    assert_eq!(web.served("example.org").await?, "second");

    define(&json!({ "cache": format!("{host}/cache") }))?;
    let [read, former] = ["web", "former"].map(|app| format!("{}.{app}.production-linux-amd64", shop.backend));
    for tag in [&read, &former] {
        web.exec(&["sh", "-c", &format!("tar -c /etc/hostname | docker import --message {tag} - {host}/cache:{tag} && docker push {host}/cache:{tag}")])?;
    }
    let (is_complete, _, caches) = cleaned(&["--apply"]).await?;
    assert_eq!((is_complete, caches.unneeded.into_values().collect::<Vec<_>>(), caches.removed.len()), (true, vec![vec![former]], 1), "a builder still reads {read}");
    Ok(())
}
