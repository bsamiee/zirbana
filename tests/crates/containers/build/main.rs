#![feature(default_field_values)]

use std::io;
use std::path::Path;
use std::process::Stdio;

use tokio::process::Command;

mod capture;
mod definition;
mod ecosystems;
mod source;

// --- [FIXTURES] ------------------------------------------------------------------------

async fn wrote(folder: &Path, path: &str, bytes: &[u8]) -> io::Result<()> {
    let file = folder.join(path);
    fs_err::tokio::create_dir_all(file.parent().unwrap_or(folder)).await?;
    fs_err::tokio::write(file, bytes).await
}

fn git_command(folder: &Path) -> Command {
    let mut command = Command::new("git");
    command.arg("-C").arg(folder).env("GIT_CONFIG_GLOBAL", "/dev/null").env("GIT_CONFIG_NOSYSTEM", "1").stdin(Stdio::null()).kill_on_drop(true);
    command
}

async fn git(folder: &Path, arguments: &[&str]) -> io::Result<String> { git_output(git_command(folder).args(arguments)).await }

async fn git_output(command: &mut Command) -> io::Result<String> {
    let output = command.output().await?;
    output.status.success().ok_or_else(|| io::Error::other(format!("{:?} ended with {}: {}", command.as_std(), output.status, String::from_utf8_lossy(&output.stderr))))?;
    Ok(String::from_utf8(output.stdout).map_err(io::Error::other)?.trim_end_matches('\n').to_owned())
}

async fn commit(folder: &Path) -> io::Result<()> {
    git(folder, &["init", "--quiet", "--initial-branch=main"]).await?;
    git(folder, &["config", "user.name", "Trial"]).await?;
    git(folder, &["config", "user.email", "trial@example.com"]).await?;
    git(folder, &["add", "--all"]).await?;
    git(folder, &["commit", "--quiet", "--message", "fixture"]).await.map(drop)
}
