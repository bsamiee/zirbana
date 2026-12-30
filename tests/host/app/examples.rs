use core::error::Error;
use core::iter;
use std::env;
use std::fs::Permissions;
use std::os::unix::fs::PermissionsExt;
use std::path::{Path, PathBuf};
use std::process::Stdio;

use itertools::Itertools;
use tempfile::TempDir;
use tokio::process::Command;

use crate::support::endpoint::docker_host;
use crate::support::examples::{self, ROOT};
use crate::support::fixtures::home_of_run;
use crate::support::{ENGINE, succeeded};

// --- [VALUES] --------------------------------------------------------------------------

const CRATES: [(&str, &str); 3] = [("zirbana-fixtures", "definition/fixtures"), ("zirbana-jobs", "messaging/jobs"), ("zirbana-resources", "definition/resources")];

const RELEASED: &str = r#"git = "https://github.com/bsamiee/zirbana", rev = "<revision>""#;

// --- [FIXTURES] ------------------------------------------------------------------------

struct Example {
    folder: TempDir,
    root: PathBuf,
}

impl Example {
    fn new(name: &str) -> Result<Self, Box<dyn Error>> {
        let folder = TempDir::new()?;
        let (root, engine) = (folder.path().join(name), folder.path().join("zirbana"));
        examples::copy(name, &root)?;
        fs_err::write(&engine, format!("#!/bin/sh\nexec env HOME='{}' DOCKER_HOST='{}' '{ENGINE}' \"$@\"\n", home_of_run()?.display(), docker_host()?))?;
        fs_err::set_permissions(engine, Permissions::from_mode(0o755))?;
        Ok(Self { folder, root })
    }

    async fn run(&self, folder: &str, program: &str, arguments: &[&str]) -> Result<(), Box<dyn Error>> {
        let programs = env::var_os("PATH").unwrap_or_default();
        let mut command = Command::new(program);
        command
            .args(arguments)
            .current_dir(self.root.join(folder))
            .env("PATH", env::join_paths(iter::once(self.folder.path().to_owned()).chain(env::split_paths(&programs)))?)
            .env("NUGET_PACKAGES", self.folder.path().join("packages"))
            .env("CARGO_TARGET_DIR", concat!(env!("CARGO_TARGET_TMPDIR"), "/examples"))
            .env("ZIRBANA_DEFINITION_CRATE", Path::new(ROOT).join("crates/definition/declarations"))
            .stdin(Stdio::null())
            .kill_on_drop(true);
        succeeded(command.output().await?).map(drop)
    }
}

// --- [TESTS] ---------------------------------------------------------------------------

#[tokio::test]
async fn a_csharp_team_defines_and_tests_a_typed_queue_that_a_library_sends_to_without_the_app() -> Result<(), Box<dyn Error>> {
    const PROGRAM: &str = "bin/Debug/net11.0";
    let orders = Example::new("orders")?;
    examples::pack(&orders.root, None).await?;
    orders.run("", "zirbana", &["generate"]).await?;
    orders.run("Shop.Tests", "dotnet", &["build", "--nologo", "--disable-build-servers"]).await?;
    fs_err::os::unix::fs::symlink(orders.folder.path().join("zirbana"), orders.root.join("Shop.Tests").join(PROGRAM).join("zirbana"))?;
    orders.run("Shop.Tests", "dotnet", &[&format!("{PROGRAM}/Shop.Tests.dll")]).await
}

#[tokio::test]
async fn a_rust_team_defines_and_tests_a_typed_queue() -> Result<(), Box<dyn Error>> {
    let receipts = Example::new("receipts")?;
    let channel = |folder: &Path| {
        Ok::<_, Box<dyn Error>>(fs_err::read_to_string(folder.join("rust-toolchain.toml"))?.lines().find_map(|line| Some(line.strip_prefix("channel")?.trim_start_matches([' ', '=']).to_owned())))
    };
    assert_eq!(channel(&receipts.root.join("shop"))?, channel(Path::new(ROOT))?, "the nightly that builds the crates of the app in its image");

    let manifest = receipts.root.join("shop/Cargo.toml");
    let declared = fs_err::read_to_string(&manifest)?;
    let local = declared.lines().map(|line| {
        let folder = CRATES.iter().find(|(name, _)| line.starts_with(name)).map(|(_, folder)| format!(r#"path = "{ROOT}/crates/{folder}""#));
        folder.map_or_else(|| line.to_owned(), |path| line.replace(RELEASED, &path))
    });
    fs_err::write(manifest, local.format("\n").to_string())?;
    fs_err::create_dir(receipts.root.join(".zirbana"))?;
    for folder in [".zirbana", "shop"] {
        fs_err::copy(Path::new(ROOT).join("Cargo.lock"), receipts.root.join(folder).join("Cargo.lock"))?;
    }
    receipts.run("", "zirbana", &["generate"]).await?;
    receipts.run("shop", "cargo", &["test", "--test", "orders"]).await
}
