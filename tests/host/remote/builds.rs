use core::num::NonZero;
use std::collections::{BTreeMap, BTreeSet};
use std::io;
use std::path::PathBuf;

use base64::Engine;
use base64::prelude::BASE64_STANDARD;
use fs_err::os::unix::fs::symlink;
use sysexits::ExitCode;
use walkdir::WalkDir;
use zirbana::literal;
use zirbana::reference::Segment;
use zirbana_accounts_tests::Outcome;
use zirbana_code_hosts_tests::committed;
use zirbana_declarations::{Builds, Process, Ready, app, base64, dockerfile, node, override_, secret, setting};
use zirbana_deployment::images::{ImageReport, RepositoryReport};
use zirbana_state::Scope;
use zirbana_state_tests::holder;

use crate::support::deployment::{Deployment, HOST};
use crate::support::programs::kill_on_stop;
use crate::support::{BUSYBOX, Invocation, Report, WITHIN, unique};

// --- [FIXTURES] ------------------------------------------------------------------------

pub(super) fn listening() -> Process { Process::new().port(8080).keep(kill_on_stop().ready(Ready::http("/"))) }

// --- [TESTS] ---------------------------------------------------------------------------

#[tokio::test]
async fn a_runner_without_the_source_releases_a_saved_build_and_a_cleanup_leaves_what_that_a_rollback_and_a_builder_need_and_waits_for_a_deployment() -> Outcome {
    const PROJECT: [(&str, &str); 4] = [
        (".gitignore", "node_modules/\n"),
        ("web/package.json", r#"{ "name": "web", "type": "module" }"#),
        ("web/package-lock.json", r#"{ "lockfileVersion": 3, "packages": { "": { "name": "web" } } }"#),
        ("web/tsconfig.json", r#"{ "compilerOptions": { "rootDir": "src" }, "include": ["src"] }"#),
    ];
    let (shop, registry) = Deployment::start("build-images").await?.with_shared_state().await?.with_registry()?;
    let ([web], page, [apps, cache]) = (&shop.machines, unique("page"), ["apps", "cache"].map(|name| registry.repository(name)));
    let site = app("web", node("web")).settings("page", &page).processes("web", listening().entry(["node", "src/server.ts"]));
    let declare = |builds: Builds| shop.declare(&shop.backend().apps(&site).environments(shop.serving(&site.select("web"), web).registry(&apps).builds(builds)));
    declare(Builds::new())?;
    committed(shop.root.path(), &PROJECT, &[])?;
    fs_err::create_dir(shop.root.path().join("web/node_modules"))?;
    symlink(concat!(env!("CARGO_MANIFEST_DIR"), "/../node_modules/typescript"), shop.root.path().join("web/node_modules/typescript"))?;
    let write = |word: &str| {
        let server = format!(
            r#"import {{ createServer }} from "node:http";
import {{ resources }} from "./zirbana/resources.ts";
createServer((_, response) => response.end("{word} " + resources().page)).listen(8080);"#
        );
        committed(shop.root.path(), &[("web/src/server.ts", &server)], &[])
    };
    let cleaned = async |arguments: &[&str]| -> Outcome<(ExitCode, RepositoryReport)> {
        let (exit, mut report) = shop.engine(&["images"]).args(arguments).answered::<ImageReport>().await?;
        Ok((exit, report.repositories.pop().ok_or_else(|| format!("no repository is listed: {report:?}"))?))
    };

    for word in ["first", "second"] {
        write(word)?;
        shop.converge().await?;
    }
    write("planned")?;
    shop.saved(&["plan", "production"]).await?;
    let (exit, repository) = cleaned(&["--apply"]).await?;
    assert_eq!((exit, repository.unneeded), (ExitCode::Ok, BTreeMap::new()), "the release, the one before it and the saved plan need all there is");
    shop.replay().text().await?;
    assert_eq!(web.served(HOST).await?, format!("planned {page}"), "a runner without the files builds from what the cleanup left");

    let (_, listed) = cleaned(&[]).await?;
    let unneeded = listed.unneeded.into_keys().collect::<BTreeSet<_>>();
    assert_eq!((listed.needed.len(), unneeded.is_empty()), (2, false), "the first release lost its last reason");
    let deployment = shop.store.open(&literal!(Name, "production"), Scope::everything().except([Segment::Operation]), &holder("apply")).await?;
    let (exit, blocked) = cleaned(&["--apply"]).await?;
    deployment.release().await?;
    assert_eq!((exit == ExitCode::Ok, blocked.removed), (false, BTreeSet::new()), "a deployment can name images that no state has yet");
    let (exit, cleaned_up) = cleaned(&["--apply"]).await?;
    assert_eq!((exit, cleaned_up.removed), (ExitCode::Ok, unneeded));

    web.exec(&["docker", "container", "prune", "--force"])?;
    web.docker.prune_images(|image, _| !image.repo_digests.iter().any(|digest| digest.starts_with(&apps)), NonZero::<usize>::MIN).await?;
    shop.elsewhere(&["rollback", "production", "--apply"]).text().await?;
    assert_eq!(web.served(HOST).await?, format!("second {page}"), "the registry still has what the machine lost");

    declare(Builds::new().cache(&cache))?;
    let [read, former] = ["web", "former"].map(|app| format!("{}.{app}.production-linux-amd64", shop.backend));
    for tag in [&read, &former] {
        web.exec(&["sh", "-c", r#"tar -c /etc/hostname | docker import --message "$1" - "$0:$1" && docker push "$0:$1""#, &cache, tag])?;
    }
    let (exit, caches) = cleaned(&["--apply"]).await?;
    assert_eq!((exit, caches.unneeded.into_values().collect::<Vec<_>>(), caches.removed.len()), (ExitCode::Ok, vec![vec![former]], 1), "a builder still reads {read}");
    Ok(())
}

#[tokio::test]
async fn a_runner_without_a_registry_builds_only_what_was_reviewed_and_the_machine_keeps_that_image_for_a_rollback() -> Outcome {
    const ENTRY: &str = "PACKAGE_ARCHIVE";
    const MOUNT: &str = "SITE_PACKAGE";
    let [page, next, footer, origin] = ["page", "page", "footer", "origin"].map(unique);
    let (mut archive, mut header) = (tar::Builder::new(Vec::new()), tar::Header::new_gnu());
    header.set_size(footer.len().try_into()?);
    archive.append_data(&mut header, "footer", footer.as_bytes())?;
    let archive = archive.into_inner()?;
    let package = BASE64_STANDARD.encode(&archive);
    let shop = Deployment::start("build-capture").await?.with_credentials([(ENTRY, package.as_str())]);
    let [web] = &shop.machines;

    let stated = setting("of no environment");
    let source = dockerfile("Dockerfile").context("public").env("ORIGIN", &stated).secrets(MOUNT, base64(secret(ENTRY)));
    let site = app("web", source).settings("origin", &stated).processes("web", listening());
    shop.declare(&shop.backend().apps(&site).environments(shop.serving(&site.select("web"), web).overrides(override_(&site).settings("origin", &origin))))?;
    let recipe = format!(
        r#"FROM {BUSYBOX}
WORKDIR /www
COPY index.html .
RUN --mount=type=secret,id={MOUNT},required=true tar -xOf /run/secrets/{MOUNT} footer >> index.html
ARG ORIGIN
RUN printf %s "$ORIGIN" >> index.html
CMD ["httpd", "-f", "-p", "8080"]"#
    );
    committed(shop.root.path(), &[("Dockerfile", &recipe), ("public/index.html", &page)], &[])?;
    committed(shop.runner.path(), &[("Dockerfile", &recipe), ("public/index.html", "another page")], &[])?;
    let plan = shop.path("plan.json");
    let saved = shop.engine(&["plan", "production", "--out"]).arg(&plan).within(WITHIN).await?;
    let (refused, changes) = web.changes(shop.replayed()).await?;
    assert_eq!((ExitCode::try_from(refused.status), changes), (Ok(ExitCode::TempFail), Vec::new()), "the plan is about another source: {}", String::from_utf8_lossy(&refused.stderr));

    committed(shop.runner.path(), &[("public/index.html", &page)], &[])?;
    let applied = shop.replayed().await?;
    Report::read(&applied)?.whole()?;
    let built = format!("{page}{footer}{origin}");
    assert_eq!(web.served(HOST).await?, built);
    let holds = |bytes: &[u8], secrets: &[&[u8]]| secrets.iter().any(|secret| bytes.windows(secret.len()).any(|window| window == *secret));
    let packed = [package.as_bytes(), &archive];
    let left = WalkDir::new(shop.path("")).into_iter().map(|entry| {
        let entry = entry?;
        let is_exposed = entry.file_type().is_file() && holds(&fs_err::read(entry.path())?, &packed);
        io::Result::Ok(is_exposed.then(|| entry.into_path()))
    });
    assert_eq!(left.filter_map(Result::transpose).collect::<io::Result<Vec<_>>>()?, Vec::<PathBuf>::new(), "files the runner is left with that hold the package, as it was given or decoded");
    let printed = [saved, refused, applied].into_iter().flat_map(|output| [output.stdout, output.stderr]).chain([fs_err::read(&plan)?]);
    let [given, decoded] = packed;
    assert!(!printed.into_iter().any(|bytes| holds(&bytes, &[given, decoded, footer.as_bytes()])), "the plan or an output holds the package or what is in it");

    committed(shop.root.path(), &[("public/index.html", &next)], &[])?;
    shop.converge().await?;
    assert_eq!(web.served(HOST).await?, format!("{next}{footer}{origin}"));
    shop.engine(&["rollback", "production", "--apply"]).text().await?;
    assert_eq!(web.served(HOST).await?, built);
    Ok(())
}
