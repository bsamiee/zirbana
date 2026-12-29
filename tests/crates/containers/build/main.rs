#![feature(default_field_values, nonpoison_mutex, sync_nonpoison)]

// --- [MODULES] -------------------------------------------------------------------------

mod development;
mod ecosystems;
mod host;
mod image;
mod source;
mod watcher;

use std::io;
use std::path::Path;
use std::process::Stdio;

use tokio::process::Command;

// --- [FIXTURES] ------------------------------------------------------------------------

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
