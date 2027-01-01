use core::iter;
use std::collections::BTreeSet;
use std::env;
use std::fs::Permissions;
use std::os::unix::fs::PermissionsExt;
use std::path::Path;
use std::process::Stdio;

use itertools::Itertools;
use tokio::process::Command;
use walkdir::WalkDir;
use zirbana_accounts_tests::Outcome;

use crate::support::checkout::Checkout;
use crate::support::{ENGINE, succeeded};

// --- [VALUES] --------------------------------------------------------------------------

pub(super) const ROOT: &str = concat!(env!("CARGO_MANIFEST_DIR"), "/..");

// --- [FIXTURES] ------------------------------------------------------------------------

async fn example(name: &str) -> Outcome<Checkout> {
    let trial = Checkout::new(name).await?;
    let (source, engine) = (Path::new(ROOT).join("examples").join(name), trial.path("zirbana"));
    let ignored = fs_err::read_to_string(source.join(".gitignore"))?;
    let ignored = ignored.lines().map(|line| line.trim_end_matches('/')).collect::<BTreeSet<_>>();
    for entry in WalkDir::new(&source).into_iter().filter_entry(|entry| entry.file_name().to_str().is_some_and(|name| !ignored.contains(name))) {
        let entry = entry?;
        let target = trial.root.path().join(entry.path().strip_prefix(&source)?);
        if entry.file_type().is_dir() { fs_err::create_dir_all(target)? } else { fs_err::copy(entry.path(), target).map(drop)? }
    }
    fs_err::write(&engine, format!("#!/bin/sh\nexec env HOME='{}' DOCKER_HOST='unix://{}' '{ENGINE}' \"$@\"\n", trial.home.path().display(), trial.socket()?.display()))?;
    fs_err::set_permissions(engine, Permissions::from_mode(0o755))?;
    Ok(trial)
}

async fn run(example: &Checkout, folder: &str, program: &str, arguments: &[&str]) -> Outcome {
    let programs = env::var_os("PATH").unwrap_or_default();
    let mut command = Command::new(program);
    command
        .args(arguments)
        .current_dir(example.root.path().join(folder))
        .env("PATH", env::join_paths(iter::once(example.home.path().to_owned()).chain(env::split_paths(&programs)))?)
        .env("NUGET_PACKAGES", example.path("packages"))
        .env("CARGO_TARGET_DIR", concat!(env!("CARGO_TARGET_TMPDIR"), "/examples"))
        .env("ZIRBANA_DEFINITION_CRATE", Path::new(ROOT).join("crates/definition/declarations"))
        .stdin(Stdio::null())
        .kill_on_drop(true);
    succeeded(command.output().await?).map(drop)
}

// --- [TESTS] ---------------------------------------------------------------------------

#[tokio::test]
async fn a_csharp_team_defines_and_tests_a_typed_queue_that_a_library_sends_to_without_the_app() -> Outcome {
    const PROGRAM: &str = "bin/Debug/net11.0";
    let orders = example("orders").await?;
    let built = orders.path("built").display().to_string();
    for package in ["Zirbana", "Zirbana.Definition", "Zirbana.Engine"] {
        let (project, version) = (format!("{ROOT}/sdks/dotnet/{package}"), concat!("-p:Version=", env!("CARGO_PKG_VERSION")));
        run(&orders, "", "dotnet", &["pack", &project, version, "--nologo", "--disable-build-servers", "--artifacts-path", &built, "--output", "vendor/zirbana"]).await?;
    }
    run(&orders, "", "zirbana", &["generate"]).await?;
    run(&orders, "Shop.Tests", "dotnet", &["build", "--nologo", "--disable-build-servers"]).await?;
    fs_err::os::unix::fs::symlink(orders.path("zirbana"), orders.root.path().join("Shop.Tests").join(PROGRAM).join("zirbana"))?;
    run(&orders, "Shop.Tests", "dotnet", &[&format!("{PROGRAM}/Shop.Tests.dll")]).await
}

#[tokio::test]
async fn a_rust_team_defines_and_tests_a_typed_queue() -> Outcome {
    const CRATES: [(&str, &str); 3] = [("zirbana-fixtures", "definition/fixtures"), ("zirbana-jobs", "messaging/jobs"), ("zirbana-resources", "definition/resources")];
    const RELEASED: &str = r#"git = "https://github.com/bsamiee/zirbana", rev = "<revision>""#;
    let receipts = example("receipts").await?;
    let (shop, locked) = (receipts.root.path().join("shop"), Path::new(ROOT).join("Cargo.lock"));
    let channel = |folder: &Path| -> Outcome<_> { Ok(fs_err::read_to_string(folder.join("rust-toolchain.toml"))?.split('"').nth(1).map(str::to_owned)) };
    assert_eq!(channel(&shop)?, channel(Path::new(ROOT))?, "the nightly that builds the crates of the app in its image");

    let declared = fs_err::read_to_string(shop.join("Cargo.toml"))?;
    let local = declared.lines().map(|line| {
        let folder = CRATES.iter().find(|(name, _)| line.starts_with(name)).map(|(_, folder)| format!(r#"path = "{ROOT}/crates/{folder}""#));
        folder.map_or_else(|| line.to_owned(), |path| line.replace(RELEASED, &path))
    });
    receipts.write("shop/Cargo.toml", &local.format("\n").to_string())?;
    receipts.write(".zirbana/Cargo.lock", &fs_err::read_to_string(&locked)?)?;
    fs_err::copy(locked, shop.join("Cargo.lock"))?;
    run(&receipts, "", "zirbana", &["generate"]).await?;
    run(&receipts, "shop", "cargo", &["test", "--test", "orders"]).await
}
