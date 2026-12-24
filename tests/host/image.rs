use std::ffi::OsStr;
use std::io;
use std::path::Path;
use std::process::Stdio;

use tokio::process::Command;

pub(crate) mod bases;
mod build;
mod registry;
mod snapshot;

fn git_command(folder: &Path) -> Command {
    let mut command = Command::new("git");
    command.arg("-C").arg(folder).env("GIT_CONFIG_GLOBAL", "/dev/null").env("GIT_CONFIG_NOSYSTEM", "1").stdin(Stdio::null()).kill_on_drop(true);
    command
}

async fn git(folder: &Path, arguments: &[&str]) -> io::Result<String> { git_output(git_command(folder).args(arguments)).await }

async fn git_output(command: &mut Command) -> io::Result<String> {
    let output = command.output().await?;
    output.status.success().ok_or_else(|| io::Error::other(format!("{:?} ended with {}: {}", command.as_std(), output.status, String::from_utf8_lossy(&output.stderr))))?;
    let stdout = String::from_utf8(output.stdout).map_err(io::Error::other)?;
    Ok(stdout.strip_suffix('\n').unwrap_or(&stdout).to_owned())
}

async fn git_tree(folder: &Path, index: &Path, paths: impl IntoIterator<Item = impl AsRef<OsStr>>) -> io::Result<String> {
    let command = || {
        let mut git = git_command(folder);
        git.env("GIT_INDEX_FILE", index);
        git
    };
    git_output(command().args(["add", "-A", "--"]).args(paths)).await?;
    git_output(command().arg("write-tree")).await
}

async fn commit(folder: &Path) -> io::Result<()> {
    git(folder, &["init", "--quiet", "--initial-branch=main"]).await?;
    git(folder, &["config", "user.name", "Trial"]).await?;
    git(folder, &["config", "user.email", "trial@example.com"]).await?;
    git(folder, &["add", "--all"]).await?;
    git(folder, &["commit", "--quiet", "--message", &format!("fixture {}", folder.display())]).await.map(drop)
}
