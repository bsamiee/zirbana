use core::assert_matches;
use core::error::Error;
use std::fs::Permissions;
use std::io;
use std::os::unix::fs::PermissionsExt;

use base64::Engine;
use base64::prelude::BASE64_STANDARD;
use oci_spec::distribution::Reference;
use serde_json::json;
use sysexits::ExitCode;
use tempfile::TempDir;
use tokio::process::Command;
use tokio::time::timeout;
use uuid::Uuid;
use zirbana_docker_tests::{Object, Service};

use crate::support::machine::{Machine, WITHIN, internet, with};
use crate::support::{BUSYBOX, Report, own, succeeded, unique};

// --- [FIXTURES] ------------------------------------------------------------------------

fn define(machine: &Machine, registry: Option<&Reference>) -> io::Result<()> {
    let site = json!({ "id": "app:web", "source": { "files": { "folder": "public" } }, "processes": { "serve": {} } });
    let registry = registry.map(|repository| format!("{}/{}", repository.registry(), repository.repository()));
    machine.define(&json!([site]), &with(machine.routed("app:web/process:serve"), &json!({ "registry": registry })))
}

async fn write(checkout: &TempDir, page: &str) -> Result<(), Box<dyn Error>> {
    Command::new("git").args(["init", "--quiet"]).arg(checkout.path()).kill_on_drop(true).status().await?.exit_ok()?;
    fs_err::create_dir_all(checkout.path().join("public"))?;
    Ok(fs_err::write(checkout.path().join("public/index.html"), page)?)
}

async fn released(machine: &Machine) -> Result<Uuid, Box<dyn Error>> { Ok(machine.state().await?.applied().ok_or("no release is applied")?.revision.id) }

// --- [TESTS] ---------------------------------------------------------------------------

#[tokio::test]
async fn a_staged_build_uses_the_apps_installed_compiler_to_place_its_reader() -> Result<(), Box<dyn Error>> {
    let (machine, page) = (Machine::with_engine("build-typescript").await?, unique("page"));
    let serve = json!({ "entry": ["node", "src/server.ts"], "port": 8080, "keep": { "ready": { "http": "/" } } });
    let app = json!({ "id": "app:web", "source": { "node": { "path": "web" } }, "settings": { "page": page }, "processes": { "serve": serve } });
    machine.define(&json!([app]), &machine.routed("app:web/process:serve"))?;
    let root = machine.author.path();
    Command::new("git").args(["init", "--quiet"]).arg(root).kill_on_drop(true).status().await?.exit_ok()?;
    fs_err::write(root.join(".gitignore"), "node_modules/\n")?;
    let web = root.join("web");
    fs_err::create_dir_all(web.join("src"))?;
    fs_err::create_dir(web.join("node_modules"))?;
    fs_err::os::unix::fs::symlink(concat!(env!("CARGO_MANIFEST_DIR"), "/../node_modules/typescript"), web.join("node_modules/typescript"))?;
    fs_err::write(web.join("package.json"), r#"{ "name": "web", "type": "module" }"#)?;
    fs_err::write(web.join("package-lock.json"), r#"{ "lockfileVersion": 3, "packages": { "": { "name": "web" } } }"#)?;
    fs_err::write(web.join("tsconfig.json"), r#"{ "compilerOptions": { "rootDir": "src" }, "include": ["src"] }"#)?;
    fs_err::write(
        web.join("src/server.ts"),
        r#"import { createServer } from "node:http";
import { resources } from "./zirbana/resources.ts";
createServer((_, response) => response.end(resources().page)).listen(8080);"#,
    )?;
    machine.converge().await?;
    assert_eq!(machine.served("example.org").await?, page);
    Ok(())
}

#[tokio::test]
async fn a_registry_gives_a_runner_without_the_source_a_saved_build_and_an_older_release() -> Result<(), Box<dyn Error>> {
    let (machine, repository, first) = (Machine::with_engine("build-registry").await?, Reference::with_tag(Service::registry(None)?.address, unique("apps"), String::new()), unique("page"));
    own(&machine.docker, &[Object::Image(&format!("{}/{}", repository.registry(), repository.repository()))])?;
    define(&machine, Some(&repository))?;
    write(&machine.author, &first).await?;
    machine.saved(&["plan", "production"]).await?;
    succeeded(machine.replayed().await?)?;
    assert_eq!(machine.served("example.org").await?, first);

    let release = released(&machine).await?;
    for page in [unique("page"), unique("page")] {
        write(&machine.author, &page).await?;
        machine.converge().await?;
        assert_eq!(machine.served("example.org").await?, page);
    }
    succeeded(machine.elsewhere(&["rollback", "production", "--to", &release.to_string(), "--apply"]).output().await?)?;
    assert_eq!(machine.served("example.org").await?, first, "the machine let go of this image two releases ago");
    Ok(())
}

#[tokio::test]
async fn a_runner_without_a_registry_builds_only_the_reviewed_dockerfile_context_with_its_argument_and_private_package() -> Result<(), Box<dyn Error>> {
    let (machine, page, footer) = (Machine::with_engine("build-capture").await?, unique("page"), unique("footer"));
    let (mount, entry) = ("SITE_PACKAGE", "PACKAGE_ARCHIVE");
    let mounted = format!("/run/secrets/{mount}");
    let app = json!({
        "id": "app:web",
        "source": { "dockerfile": {
            "path": "Dockerfile", "context": "public",
            "env": { "ORIGIN": { "output": { "from": "route:example.org", "field": "url" } } }, "secrets": { mount: { "base64": { "value": { "secret": { "name": entry } } } } }
        } },
        "processes": { "serve": { "port": 8080, "keep": { "ready": { "http": "/" } } } }
    });
    let video = json!({ "id": "app:video", "source": { "files": { "folder": "video" } }, "processes": { "serve": {} } });
    machine.define(&json!([app, video]), &machine.routed("app:web/process:serve"))?;
    let recipe = format!(
        r#"FROM {BUSYBOX}
WORKDIR /www
COPY index.html .
RUN --mount=type=secret,id={mount},required=true tar -xOf {mounted} footer >> index.html
ARG ORIGIN
RUN printf %s "$ORIGIN" >> index.html
CMD ["httpd", "-f", "-p", "8080"]"#
    );
    write(&machine.author, &page).await?;
    write(&machine.runner, &unique("page")).await?;
    for root in [&machine.author, &machine.runner].map(TempDir::path) {
        fs_err::write(root.join("Dockerfile"), &recipe)?;
        fs_err::write(root.join(".gitattributes"), "*.bin filter=lfs\n")?;
        fs_err::create_dir(root.join("video"))?;
        let asset = root.join("video/raw.bin");
        fs_err::write(&asset, format!("version https://git-lfs.github.com/spec/v1\noid sha256:{:064}\nsize 123\n", 0))?;
        fs_err::set_permissions(asset, Permissions::from_mode(0o000))?;
    }
    let mut archive = tar::Builder::new(Vec::new());
    let mut header = tar::Header::new_gnu();
    header.set_size(footer.len().try_into()?);
    archive.append_data(&mut header, "footer", footer.as_bytes())?;
    let package = BASE64_STANDARD.encode(archive.into_inner()?);
    let plan = machine.path("plan.json");
    let run = async |mut command: Command| -> Result<_, Box<dyn Error>> { Ok(timeout(WITHIN, command.arg(&plan).envs(internet()).env(entry, &package).output()).await??) };
    let saved = run(machine.engine(&["plan", "production", "app:web", "--out"])).await?;
    saved.status.exit_ok().map_err(|error| format!("{error}: {}", String::from_utf8_lossy(&saved.stderr)))?;
    let replay = || run(machine.elsewhere(&["apply", "--json", "--plan"]));
    let before = machine.state().await?.fingerprint()?;
    let (refused, changes) = machine.changes(replay()).await?;
    assert_eq!((ExitCode::try_from(refused.status), changes, machine.state().await?.fingerprint()?), (Ok(ExitCode::DataErr), Vec::new(), before), "{}", String::from_utf8_lossy(&refused.stderr));

    fs_err::write(machine.runner.path().join("public/index.html"), &page)?;
    let applied = replay().await?;
    Report::read(&applied)?.whole()?;
    let container = machine.project.container_name("app.web.serve.1");
    let image = machine.docker.image_of(&container).await?;
    assert_matches!(machine.docker.file_status(&container, &mounted).await?, None);
    let records = [fs_err::read(plan)?, serde_json::to_vec(&machine.state().await?)?, serde_json::to_vec(&image.config.ok_or("no image configuration")?)?];
    let printed = [&saved, &refused, &applied].into_iter().flat_map(|output| [&output.stdout, &output.stderr]);
    let exposed = printed.chain(&records).any(|bytes| bytes.windows(package.len()).any(|window| window == package.as_bytes()));
    assert_eq!((machine.served("example.org").await?, exposed), (format!("{page}{footer}http://example.org"), false));
    Ok(())
}

#[tokio::test]
async fn a_rollback_keeps_the_live_page_when_its_target_was_forgotten_and_restores_a_retained_image() -> Result<(), Box<dyn Error>> {
    let (machine, [first, second, third]) = (Machine::with_engine("build-rollback").await?, [(); 3].map(|()| unique("page")));
    define(&machine, None)?;
    write(&machine.author, &first).await?;
    machine.converge().await?;
    let oldest = released(&machine).await?;
    for page in [&second, &third] {
        write(&machine.author, page).await?;
        machine.converge().await?;
    }

    let refusing = async { Ok(machine.engine(&["rollback", "production", "--to", &oldest.to_string(), "--apply"]).output().await?) };
    let (refused, changed) = machine.changes(refusing).await?;
    let retained = machine.state().await?.history().map(|entry| entry.release.revision.id).find(|&id| id == oldest);
    assert_eq!((ExitCode::try_from(refused.status), retained, changed, machine.served("example.org").await?), (Ok(ExitCode::DataErr), None, Vec::new(), third));

    succeeded(machine.engine(&["rollback", "production", "--apply"]).output().await?)?;
    assert_eq!(machine.served("example.org").await?, second);
    Ok(())
}
