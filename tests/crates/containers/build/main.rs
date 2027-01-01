#![feature(default_field_values, nonpoison_mutex, sync_nonpoison)]

use std::io;
use std::path::Path;
use std::process::Stdio;

use tokio::process::Command;
use zirbana_build::{BuildError, Capture, Evaluation, Image, WorkingTree};

// --- [MODULES] -------------------------------------------------------------------------

mod development;
mod ecosystems;
mod host;
mod image;
mod source;
mod watcher;

// --- [OPERATIONS] ----------------------------------------------------------------------

async fn shell(folder: &Path, script: &str, arguments: &[&str]) -> io::Result<String> {
    let mut command = Command::new("sh");
    command.args(["-ec", script, "sh"]).args(arguments).current_dir(folder).stdin(Stdio::null()).kill_on_drop(true);
    command.envs([("GIT_CONFIG_GLOBAL", "/dev/null"), ("GIT_CONFIG_NOSYSTEM", "1"), ("GIT_ALLOW_PROTOCOL", "file"), ("JJ_CONFIG", "/dev/null")]);
    command.envs([("GIT_CONFIG_COUNT", "1"), ("GIT_CONFIG_KEY_0", "maintenance.auto"), ("GIT_CONFIG_VALUE_0", "false")]);
    command.envs(["GIT_AUTHOR_NAME", "GIT_AUTHOR_EMAIL", "GIT_COMMITTER_NAME", "GIT_COMMITTER_EMAIL"].map(|name| (name, "trial")));
    let output = command.output().await?;
    output.status.success().ok_or_else(|| io::Error::other(format!("{script}\nended with {}: {}", output.status, String::from_utf8_lossy(&output.stderr))))?;
    String::from_utf8(output.stdout).map_err(io::Error::other)
}

async fn wrote(folder: &Path, files: impl IntoIterator<Item = (impl AsRef<Path>, impl AsRef<[u8]>)>) -> io::Result<()> {
    for (path, bytes) in files {
        let file = folder.join(path);
        fs_err::tokio::create_dir_all(file.with_file_name("")).await?;
        fs_err::tokio::write(file, bytes).await?;
    }
    Ok(())
}

async fn unasked(_: Evaluation<'_>) -> Result<Vec<u8>, BuildError> { Ok(Vec::new()) }
async fn capture(folder: &Path, image: &Image) -> Result<Capture, BuildError> { WorkingTree::read(folder, None).await?.capture(image, unasked).await }
