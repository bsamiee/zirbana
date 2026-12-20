use core::assert_matches;
use core::error::Error;
use core::net::Ipv4Addr;
use core::ops::RangeInclusive;
use core::time::Duration;
use std::fs::Permissions;
use std::io;
use std::os::unix::fs::PermissionsExt;
use std::path::{Path, PathBuf};
use std::process::Stdio;

use fs_err::tokio::symlink;
use futures::future::Either;
use futures::{StreamExt, TryStreamExt, stream};
use rstest::rstest;
use tempfile::TempDir;
use tokio::io::{AsyncReadExt, AsyncWriteExt};
use tokio::net::{TcpListener, TcpSocket, TcpStream};
use tokio::process::Command;
use tokio::task::JoinSet;
use tokio::time::timeout;
use zirbana_docker::At;
use zirbana_image::{ImageError, SnapshotRefusal};
use zirbana_image::repository::{Server, serve};
use zirbana_image::snapshot::{ChangedPath, WorkingTree, snapshot};

use crate::image::bases::Trial;
use crate::image::{commit, git, git_command, git_tree};

const SNAPSHOT_REFS: &str = "refs/zirbana/snapshots/";

async fn ephemeral_ports() -> io::Result<RangeInclusive<u16>> {
    let keys = cfg_select! {
        target_os = "macos" => ["net.inet.ip.portrange.first", "net.inet.ip.portrange.last"].as_slice(),
        target_os = "linux" => ["net.ipv4.ip_local_port_range"].as_slice(),
    };
    let output = Command::new("sysctl").arg("-n").args(keys).stdin(Stdio::null()).output().await?;
    output.status.success().ok_or_else(|| io::Error::other(format!("sysctl {keys:?} ended with {}: {}", output.status, String::from_utf8_lossy(&output.stderr))))?;
    let stated = String::from_utf8_lossy(&output.stdout);
    let bounds = stated.split_ascii_whitespace().map(str::parse::<u16>).collect::<Result<Vec<_>, _>>().map_err(io::Error::other)?;
    let [first, last] = <[_; 2]>::try_from(bounds).map_err(|_| io::Error::other(format!("sysctl {keys:?} states no first and last port: {stated}")))?;
    Ok(first..=last)
}

async fn wrote(folder: &Path, path: &str, bytes: &[u8]) -> io::Result<()> {
    let file = folder.join(path);
    fs_err::tokio::create_dir_all(file.parent().unwrap_or(folder)).await?;
    fs_err::tokio::write(file, bytes).await
}

async fn committed(folder: &Path) -> io::Result<()> {
    stream::iter([
        ("apps/web/index.js", "console.log('web')\n"),
        ("apps/web/package.json", "{\"name\":\"web\"}\n"),
        ("apps/api/main.py", "print('api')\n"),
        ("libs/x/lib.js", "export const x = 1\n"),
        ("root.txt", "root\n"),
        (".gitignore", "*.log\n"),
    ])
    .then(|(path, bytes)| wrote(folder, path, bytes.as_bytes()))
    .try_collect::<()>()
    .await?;
    commit(folder).await
}

async fn repository() -> io::Result<(TempDir, PathBuf)> {
    let home = TempDir::new()?;
    let checkout = home.path().join("repository");
    committed(&checkout).await?;
    Ok((home, checkout))
}

async fn oracle(folder: &Path, pathspecs: &[&str]) -> io::Result<String> {
    let copy = TempDir::new()?;
    let index = copy.path().join("index");
    fs_err::tokio::copy(folder.join(".git/index"), &index).await?;
    git_tree(folder, &index, pathspecs).await
}

async fn index(folder: &Path) -> io::Result<Vec<u8>> { fs_err::tokio::read(folder.join(".git/index")).await }

async fn staged_and_on_disk(folder: &Path) -> io::Result<()> {
    wrote(folder, "apps/web/index.js", b"console.log('changed on disk')\n").await?;
    wrote(folder, "apps/web/new.js", b"untracked\n").await?;
    wrote(folder, "apps/web/debug.log", b"ignored\n").await?;
    wrote(folder, "apps/web/package.json", b"{\"name\":\"web\",\"staged\":true}\n").await?;
    git(folder, &["add", "apps/web/package.json"]).await?;
    wrote(folder, "apps/web/package.json", b"{\"name\":\"web\",\"staged\":false}\n").await?;
    wrote(folder, "root.txt", b"staged outside\n").await?;
    git(folder, &["add", "root.txt"]).await?;
    wrote(folder, "libs/x/lib.js", b"export const x = 2\n").await
}

async fn removed(folder: &Path) -> io::Result<()> {
    fs_err::tokio::remove_file(folder.join("apps/web/index.js")).await?;
    git(folder, &["rm", "-q", "--cached", "libs/x/lib.js"]).await?;
    fs_err::tokio::rename(folder.join("apps/api/main.py"), folder.join("apps/api/app.py")).await
}

async fn crlf_under_autocrlf(folder: &Path) -> io::Result<()> {
    git(folder, &["config", "core.autocrlf", "true"]).await?;
    wrote(folder, "apps/web/index.js", b"one\r\ntwo\r\n").await?;
    wrote(folder, "apps/web/new.js", b"three\r\n").await
}

async fn crlf_under_text_auto(folder: &Path) -> io::Result<()> {
    wrote(folder, "apps/.gitattributes", b"* text=auto\n").await?;
    wrote(folder, "apps/web/index.js", b"one\r\ntwo\r\n").await?;
    wrote(folder, "apps/web/blob.bin", b"\0\r\n\x01").await
}

async fn clean_filter(folder: &Path) -> io::Result<()> {
    git(folder, &["config", "filter.upper.clean", "tr a-z A-Z"]).await?;
    wrote(folder, ".gitattributes", b"*.up filter=upper\n").await?;
    wrote(folder, "apps/web/shout.up", b"quiet words\n").await
}

async fn links(folder: &Path) -> io::Result<()> {
    symlink("../../root.txt", folder.join("apps/web/root")).await?;
    fs_err::tokio::remove_file(folder.join("apps/web/package.json")).await?;
    symlink("index.js", folder.join("apps/web/package.json")).await
}

async fn executable(folder: &Path) -> io::Result<()> {
    fs_err::tokio::set_permissions(folder.join("apps/web/index.js"), Permissions::from_mode(0o755)).await?;
    wrote(folder, "apps/web/run.sh", b"#!/bin/sh\n").await?;
    fs_err::tokio::set_permissions(folder.join("apps/web/run.sh"), Permissions::from_mode(0o755)).await
}

async fn executable_without_file_mode(folder: &Path) -> io::Result<()> {
    git(folder, &["config", "core.fileMode", "false"]).await?;
    wrote(folder, "apps/web/index.js", b"console.log('changed')\n").await?;
    executable(folder).await
}

async fn link_without_symlinks(folder: &Path) -> io::Result<()> {
    symlink("../../root.txt", folder.join("apps/web/root")).await?;
    git(folder, &["add", "apps/web/root"]).await?;
    git(folder, &["commit", "-q", "-m", "link"]).await?;
    git(folder, &["config", "core.symlinks", "false"]).await?;
    fs_err::tokio::remove_file(folder.join("apps/web/root")).await?;
    wrote(folder, "apps/web/root", b"../../libs/x/lib.js").await
}

async fn reachable(origin: &Path) -> io::Result<(String, Server)> {
    let taken = snapshot(&origin.join(".zirbana/snapshots"), origin, Vec::new()).await.map_err(Trial::from).map_err(io::Error::other)?;
    let held = serve(&taken).await.map_err(io::Error::other)?;
    Ok((format!("git://127.0.0.1:{}/{}", held.address.port(), held.path), held))
}

async fn challenging() -> io::Result<(String, JoinSet<io::Result<()>>)> {
    async fn answered(listener: TcpListener) -> io::Result<()> {
        stream::repeat(())
            .then(|()| listener.accept())
            .try_for_each(async |(mut stream, _)| {
                stream.write_all(b"HTTP/1.1 401 Unauthorized\r\nWWW-Authenticate: Basic realm=\"origin\"\r\nContent-Length: 0\r\nConnection: close\r\n\r\n").await?;
                stream.shutdown().await?;
                tokio::io::copy(&mut stream, &mut tokio::io::sink()).await?;
                Ok(())
            })
            .await
    }
    let listener = TcpListener::bind((Ipv4Addr::LOCALHOST, 0)).await?;
    let port = listener.local_addr()?.port();
    let mut server = JoinSet::new();
    server.spawn(answered(listener));
    Ok((format!("http://127.0.0.1:{port}/origin.git"), server))
}

async fn submodule_from(folder: &Path, url: Option<&str>) -> io::Result<Option<Server>> {
    let origin = folder.join("../origin");
    committed(&origin).await?;
    let first = git(&origin, &["rev-parse", "HEAD"]).await?;
    wrote(&origin, "root.txt", b"second\n").await?;
    git(&origin, &["commit", "-q", "-am", "second"]).await?;
    let (url, server) = match url {
        Some(url) => (url.to_owned(), None),
        None => reachable(&origin).await.map(|(address, held)| (address, Some(held)))?,
    };
    git(folder, &["-c", "protocol.file.allow=always", "submodule", "add", "-q", "../origin", "apps/sub"]).await?;
    git(folder, &["config", "-f", ".gitmodules", "submodule.apps/sub.url", &url]).await?;
    git(&folder.join("apps/sub"), &["checkout", "-q", &first]).await?;
    git(folder, &["commit", "-q", "-am", "submodule"]).await?;
    git(&folder.join("apps/sub"), &["checkout", "-q", "main"]).await.map(|_| server)
}

async fn submodule_moved(folder: &Path) -> io::Result<Option<Server>> { submodule_from(folder, None).await }

async fn submodule_staged(folder: &Path) -> io::Result<Option<Server>> {
    let server = submodule_moved(folder).await?;
    git(folder, &["add", "apps/sub"]).await.map(|_| server)
}

async fn submodule_moved_under_diff_ignore(folder: &Path) -> io::Result<Option<Server>> {
    let server = submodule_moved(folder).await?;
    git(folder, &["config", "diff.ignoreSubmodules", "all"]).await.map(|_| server)
}

async fn submodule_ignored_in_gitmodules(folder: &Path) -> io::Result<Option<Server>> {
    let server = submodule_moved(folder).await?;
    git(folder, &["config", "-f", ".gitmodules", "submodule.apps/sub.ignore", "all"]).await.map(|_| server)
}

async fn submodule_dirty(folder: &Path) -> io::Result<Option<Server>> {
    let server = submodule_moved(folder).await?;
    wrote(folder, "apps/sub/root.txt", b"uncommitted\n").await.map(|()| server)
}

async fn submodule_untracked(folder: &Path) -> io::Result<Option<Server>> {
    let server = submodule_moved(folder).await?;
    wrote(folder, "apps/sub/new.txt", b"untracked\n").await.map(|()| server)
}

async fn submodule_nested(folder: &Path) -> io::Result<Server> {
    let (inner, origin) = (folder.join("../inner"), folder.join("../origin"));
    tokio::try_join!(committed(&inner), committed(&origin))?;
    let (url, server) = reachable(&origin).await?;
    git(&origin, &["-c", "protocol.file.allow=always", "submodule", "add", "-q", "../inner", "inner"]).await?;
    git(&origin, &["config", "-f", ".gitmodules", "submodule.inner.url", "git@example.invalid:inner.git"]).await?;
    git(&origin, &["commit", "-q", "-am", "inner"]).await?;
    git(folder, &["-c", "protocol.file.allow=always", "submodule", "add", "-q", "../origin", "apps/sub"]).await?;
    git(folder, &["config", "-f", ".gitmodules", "submodule.apps/sub.url", &url]).await?;
    git(folder, &["commit", "-q", "-am", "submodule"]).await.map(|_| server)
}

async fn submodule_url_holding_nul(folder: &Path) -> io::Result<()> {
    submodule_from(folder, Some("git@example.invalid:origin.git")).await?;
    let listed = fs_err::tokio::read_to_string(folder.join(".gitmodules")).await?;
    wrote(folder, ".gitmodules", listed.replace("origin.git", "ori\0gin.git").as_bytes()).await?;
    git(folder, &["add", ".gitmodules"]).await?;
    git(folder, &["commit", "-q", "-m", "nul"]).await.map(drop)
}

async fn conflicted(folder: &Path, path: &str) -> io::Result<()> {
    git(folder, &["checkout", "-q", "-b", "other"]).await?;
    wrote(folder, path, b"other\n").await?;
    git(folder, &["commit", "-q", "-am", "other"]).await?;
    git(folder, &["checkout", "-q", "main"]).await?;
    wrote(folder, path, b"main\n").await?;
    git(folder, &["commit", "-q", "-am", "main"]).await?;
    let merged = git_command(folder).args(["merge", "-q", "other"]).stdout(Stdio::null()).status().await?;
    let unmerged = git(folder, &["diff", "--name-only", "--diff-filter=U"]).await?;
    assert_eq!((merged.code(), unmerged.as_str()), (Some(1), path), "Git must report the fixture's conflict on {path}");
    Ok(())
}

async fn large_file_outside(folder: &Path) -> io::Result<()> {
    wrote(folder, ".gitattributes", b"*.bin filter=lfs diff=lfs merge=lfs -text\n").await?;
    wrote(folder, "data.bin", b"version https://git-lfs.github.com/spec/v1\n").await?;
    git(folder, &["add", ".gitattributes", "data.bin"]).await.map(drop)
}

#[rstest]
#[case::staged_and_on_disk(staged_and_on_disk, &["apps"])]
#[case::staged_and_on_disk_whole(staged_and_on_disk, &[])]
#[case::removed(removed, &["apps"])]
#[case::crlf_under_autocrlf(crlf_under_autocrlf, &["apps"])]
#[case::crlf_under_text_auto(crlf_under_text_auto, &["apps"])]
#[case::clean_filter(clean_filter, &["apps"])]
#[case::links(links, &["apps"])]
#[case::executable(executable, &["apps"])]
#[case::executable_without_file_mode(executable_without_file_mode, &["apps"])]
#[case::link_without_symlinks(link_without_symlinks, &["apps"])]
#[case::submodule_moved_under_diff_ignore(submodule_moved_under_diff_ignore, &["apps"])]
#[case::submodule_ignored_in_gitmodules(submodule_ignored_in_gitmodules, &[])]
#[case::conflict_inside(async |folder: &Path| conflicted(folder, "apps/web/index.js").await, &["apps"])]
#[case::large_file_outside(large_file_outside, &["apps"])]
#[case::two_paths(staged_and_on_disk, &["apps/web", "libs"])]
#[tokio::test]
async fn a_snapshot_is_the_tree_git_writes_from_a_copy_of_the_index<T>(#[case] changed: impl AsyncFn(&Path) -> io::Result<T>, #[case] pathspecs: &[&str]) -> Result<(), Box<dyn Error>> {
    let (home, folder) = repository().await?;
    let _fixture = changed(&folder).await?;
    let (before, want) = (index(&folder).await?, oracle(&folder, pathspecs).await?);
    let head = git(&folder, &["rev-parse", "HEAD"]).await?;
    let taken = snapshot(&home.path().join(".zirbana/snapshots"), &folder, pathspecs.iter().map(|&pathspec| pathspec.to_owned()).collect()).await.map_err(Trial::from)?;
    assert_eq!(taken.tree.to_string(), want, "the tree of `git add -A -- {pathspecs:?}` from a copied index");
    assert_eq!(index(&folder).await?, before, "the user's index is untouched");
    assert_ne!(want, git(&folder, &["rev-parse", "HEAD:"]).await?, "the case changed what a build reads");
    let named = git(&folder, &["show", "-s", "--format=%H%n%P%n%T%n%an <%ae>", &format!("{SNAPSHOT_REFS}{want}")]).await?;
    assert_eq!(named, format!("{}\n{head}\n{want}\nTrial <trial@example.com>", taken.commit), "the Git ref names the captured commit, its parent, tree and author");
    Ok(())
}

#[rstest]
#[case::dirty_and_staged(staged_and_on_disk, &["apps/web/index.js", "apps/web/new.js", "apps/web/package.json", "root.txt"])]
#[case::normalized_line_endings(crlf_under_autocrlf, &["apps/web/index.js", "apps/web/new.js"])]
#[tokio::test]
async fn the_source_report_lists_staged_changes_and_selected_working_tree_blobs(#[case] changed: impl AsyncFn(&Path) -> io::Result<()>, #[case] files: &[&str]) -> Result<(), Box<dyn Error>> {
    let home = TempDir::new()?;
    committed(home.path()).await?;
    changed(home.path()).await?;
    let tree = oracle(home.path(), &["apps"]).await?;
    let expected = stream::iter(files)
        .then(async |&path| {
            let size = git(home.path(), &["cat-file", "-s", &format!("{tree}:{path}")]).await?.parse().map_err(io::Error::other)?;
            Ok::<_, io::Error>((path.to_owned(), ChangedPath::Blob { size }))
        })
        .try_collect::<Vec<_>>()
        .await?;
    let taken = snapshot(&home.path().join(".zirbana/snapshots"), home.path(), vec!["apps".to_owned()]).await.map_err(Trial::from)?;
    let entered = taken.entered.iter().map(|(path, &entered)| (path.to_string(), entered)).collect::<Vec<_>>();
    assert_eq!(
        (taken.revision.map(|revision| revision.to_string()), taken.epoch.as_second().to_string(), entered),
        (Some(git(home.path(), &["rev-parse", "HEAD"]).await?), git(home.path(), &["log", "-1", "--format=%ct", "HEAD"]).await?, expected,),
        "the report names HEAD, its commit time and the sizes of the blobs Git writes for the selected inputs"
    );
    Ok(())
}

#[rstest]
#[case::staged(submodule_staged)]
#[case::on_disk(submodule_moved)]
#[tokio::test]
async fn a_snapshot_states_a_moved_submodule_by_the_commit_it_takes(#[case] moved: impl AsyncFn(&Path) -> io::Result<Option<Server>>) -> Result<(), Box<dyn Error>> {
    let (home, folder) = repository().await?;
    let server = moved(&folder).await?.ok_or_else(|| io::Error::other("the submodule's Git origin is absent"))?;
    let before = index(&folder).await?;
    let expected = oracle(&folder, &["apps"]).await?;
    let original = git(&folder, &["rev-parse", "HEAD:apps/sub"]).await?;
    let checked_out = git(&folder.join("apps/sub"), &["rev-parse", "HEAD"]).await?;
    let taken = snapshot(&home.path().join(".zirbana/snapshots"), &folder, vec!["apps".to_owned()]).await;
    server.close().await?;
    let taken = taken.map_err(Trial::from)?;
    assert_ne!(checked_out, original, "the submodule fixture moves the gitlink");
    assert_eq!(
        (taken.tree.to_string(), taken.submodules, taken.entered.iter().map(|(path, &entered)| (path.to_string(), entered)).collect::<Vec<_>>()),
        (expected, true, vec![("apps/sub".to_owned(), ChangedPath::Commit { id: checked_out.parse()? })]),
        "the snapshot reports the moved commit and takes the same gitlink as native Git"
    );
    assert_eq!(index(&folder).await?, before, "taking a moved gitlink preserves the checkout index");
    Ok(())
}

#[tokio::test]
async fn a_snapshot_takes_paths_outside_a_submodule_with_no_reachable_origin() -> Result<(), Box<dyn Error>> {
    let (home, folder) = repository().await?;
    submodule_from(&folder, Some("../origin")).await?;
    wrote(&folder, "libs/x/lib.js", b"export const x = 83\n").await?;
    let expected = oracle(&folder, &["libs"]).await?;
    let taken = snapshot(&home.path().join(".zirbana/snapshots"), &folder, vec!["libs".to_owned()]).await.map_err(Trial::from)?;
    assert_eq!((taken.tree.to_string(), taken.submodules), (expected, false), "the selected library is captured without requiring the sibling submodule's origin");
    Ok(())
}

#[tokio::test]
async fn a_clean_tree_names_head() -> Result<(), Box<dyn Error>> {
    let home = TempDir::new()?;
    committed(home.path()).await?;
    wrote(home.path(), "notes/outside.txt", b"outside every path\n").await?;
    let taken = snapshot(&home.path().join(".zirbana/snapshots"), home.path(), vec!["apps".to_owned()]).await.map_err(Trial::from)?;
    let (head, tree) = (git(home.path(), &["rev-parse", "HEAD"]).await?, git(home.path(), &["rev-parse", "HEAD:"]).await?);
    let named = git(home.path(), &["rev-parse", &format!("{SNAPSHOT_REFS}{tree}")]).await?;
    assert_eq!((taken.tree.to_string(), taken.commit.to_string(), named), (tree, head.clone(), head), "a clean tree's ref points at HEAD, and a file outside every path is never read");
    Ok(())
}

#[tokio::test]
async fn a_laptop_s_uncommitted_work_and_a_shallow_clone_of_it_committed_give_one_tree() -> Result<(), Box<dyn Error>> {
    let home = TempDir::new()?;
    let (laptop, pushed, ci) = (home.path().join("laptop"), home.path().join("pushed"), home.path().join("ci"));
    committed(&laptop).await?;
    wrote(&laptop, "libs/x/lib.js", b"export const x = 1\n// one\n").await?;
    git(&laptop, &["commit", "-q", "-am", "second"]).await?;
    git(home.path(), &["clone", "-q", "--bare", "laptop", "origin.git"]).await?;
    staged_and_on_disk(&laptop).await?;
    let work = snapshot(&home.path().join(".zirbana/snapshots"), &laptop, Vec::new()).await.map_err(Trial::from)?;
    git(home.path(), &["clone", "-q", "origin.git", "pushed"]).await?;
    stream::iter(["apps/web/index.js", "apps/web/new.js", "apps/web/package.json", "root.txt", "libs/x/lib.js"])
        .then(async |path| {
            fs_err::tokio::copy(laptop.join(path), pushed.join(path)).await?;
            Ok::<(), io::Error>(())
        })
        .try_collect::<()>()
        .await?;
    git(&pushed, &["-c", "user.name=CI", "-c", "user.email=ci@example.com", "add", "-A"]).await?;
    git(&pushed, &["-c", "user.name=CI", "-c", "user.email=ci@example.com", "commit", "-q", "-m", "work"]).await?;
    git(&pushed, &["push", "-q", "origin", "main"]).await?;
    git(home.path(), &["clone", "-q", "--no-local", "--depth", "1", "origin.git", "ci"]).await?;
    let clean = snapshot(&home.path().join(".zirbana/snapshots"), &ci, Vec::new()).await.map_err(Trial::from)?;
    assert_eq!(git(&ci, &["rev-parse", "--is-shallow-repository"]).await?, "true", "the CI clone is shallow");
    assert_eq!(work.tree, clean.tree, "uncommitted work on a laptop and that work committed in a shallow clone give one tree id");
    assert_eq!(clean.commit.to_string(), git(&ci, &["rev-parse", "HEAD"]).await?, "a clean clone's snapshot is its HEAD");
    Ok(())
}

async fn large_file_inside(folder: &Path) -> io::Result<()> {
    wrote(folder, ".gitattributes", b"*.bin filter=lfs diff=lfs merge=lfs -text\n").await?;
    wrote(folder, "apps/web/model.bin", b"version https://git-lfs.github.com/spec/v1\n").await
}

async fn large_file_committed(folder: &Path) -> io::Result<()> {
    large_file_inside(folder).await?;
    git(folder, &["add", "-A"]).await?;
    git(folder, &["commit", "-q", "-m", "model"]).await.map(drop)
}

#[rstest]
#[case::large_file_untracked(large_file_inside, "apps/web/model.bin", SnapshotRefusal::Stored)]
#[case::large_file_tracked(large_file_committed, "apps/web/model.bin", SnapshotRefusal::Stored)]
#[case::submodule_dirty(submodule_dirty, "apps/sub", SnapshotRefusal::Unclean)]
#[case::submodule_untracked(submodule_untracked, "apps/sub", SnapshotRefusal::Unclean)]
#[case::submodule_dirty_under_diff_ignore(
    async |folder: &Path| {
        let server = submodule_dirty(folder).await?;
        git(folder, &["config", "diff.ignoreSubmodules", "all"]).await.map(|_| server)
    },
    "apps/sub",
    SnapshotRefusal::Unclean
)]
#[case::submodule_dirty_ignored_by_its_own_setting(
    async |folder: &Path| {
        let server = submodule_dirty(folder).await?;
        git(folder, &["config", "submodule.apps/sub.ignore", "dirty"]).await.map(|_| server)
    },
    "apps/sub",
    SnapshotRefusal::Unclean
)]
#[case::submodule_relative(async |folder: &Path| submodule_from(folder, Some("../origin")).await, "apps/sub", SnapshotRefusal::Unreached)]
#[case::submodule_over_ssh(async |folder: &Path| submodule_from(folder, Some("git@example.invalid:origin.git")).await, "apps/sub", SnapshotRefusal::Unreached)]
#[case::submodule_asking_a_credential(async |folder: &Path| {
    let (url, server) = challenging().await?;
    submodule_from(folder, Some(&url)).await.map(|_| server)
}, "apps/sub", SnapshotRefusal::Unreached)]
#[case::submodule_nested_over_ssh(submodule_nested, "apps/sub/inner", SnapshotRefusal::Unreached)]
#[case::submodule_url_holding_nul(submodule_url_holding_nul, "apps/sub", SnapshotRefusal::Nul)]
#[case::unmerged_outside(async |folder: &Path| conflicted(folder, "libs/x/lib.js").await, "libs/x/lib.js", SnapshotRefusal::Unmerged)]
#[tokio::test]
async fn a_path_no_builder_can_take_is_refused_by_name<T>(#[case] changed: impl AsyncFn(&Path) -> io::Result<T>, #[case] named: &str, #[case] reason: SnapshotRefusal) -> Result<(), Box<dyn Error>> {
    let (home, folder) = repository().await?;
    let _fixture = changed(&folder).await?;
    let before = index(&folder).await?;
    let taken = snapshot(&home.path().join(".zirbana/snapshots"), &folder, vec!["apps".to_owned()]).await;
    assert_matches!(
        &taken,
        Err(failures) if matches!(
            failures.split_first(),
            (ImageError::Unsnapped { refused }, []) if refused.iter().map(|(path, refusal)| (path.to_string(), *refusal)).eq([(named.to_owned(), reason)])
        ),
        "`{named}` alone is refused, as {reason:?}"
    );
    assert_eq!(index(&folder).await?, before, "refusing {named} preserves the original index");
    assert_eq!(git(&folder, &["for-each-ref", "--format=%(refname)", SNAPSHOT_REFS]).await?, "", "refusing {named} publishes no snapshot ref");
    Ok(())
}

#[tokio::test]
async fn a_submodule_remote_no_connection_reaches_fails_the_snapshot_with_the_command_git_ran() -> Result<(), Box<dyn Error>> {
    let (home, folder) = repository().await?;
    let closed = TcpSocket::new_v4()?;
    closed.bind((Ipv4Addr::LOCALHOST, 0).into())?;
    let url = format!("http://127.0.0.1:{}/origin.git", closed.local_addr()?.port());
    submodule_from(&folder, Some(&url)).await?;
    let taken = snapshot(&home.path().join(".zirbana/snapshots"), &folder, vec!["apps".to_owned()]).await;
    assert_matches!(
        &taken,
        Err(failures) if matches!(failures.split_first(), (ImageError::Exited { at: At::Here, command, status: 128, said }, [])
            if command.ends_with(&format!(r#""ls-remote" "{url}" "HEAD""#)) && said.contains(&url)),
        "a remote whose port refuses the connection fails the snapshot with `git ls-remote {url} HEAD` and what Git said, never a refusal that blames the remote"
    );
    Ok(())
}

#[tokio::test]
async fn a_builder_can_fetch_an_earlier_commit_after_the_same_tree_acquires_a_new_parent() -> Result<(), Box<dyn Error>> {
    let (home, folder) = repository().await?;
    let changed = "apps/web/index.js";
    let contents = b"console.log('build from working copy')\n";
    wrote(&folder, changed, contents).await?;
    let tree = oracle(&folder, &["apps"]).await?;
    let parent = git(&folder, &["rev-parse", "HEAD"]).await?;
    assert_ne!(tree, git(&folder, &["rev-parse", "HEAD:"]).await?, "the builder must receive working-copy changes");
    let capture = async || snapshot(&home.path().join("snapshots"), &folder, vec!["apps".to_owned()]).await.map_err(Trial::from);
    let original = capture().await?;
    git(&folder, &["config", "user.name", "Another Author"]).await?;
    let repeated = capture().await?;
    assert_eq!((repeated.tree, repeated.commit), (original.tree, original.commit), "reusing the snapshot keeps its identity when Git would create a different commit");
    git(&folder, &["commit", "-q", "--allow-empty", "-m", "advanced revision"]).await?;
    let next = git(&folder, &["rev-parse", "HEAD"]).await?;
    let replacement = capture().await?;
    assert_ne!(replacement.commit, original.commit, "the same tree over a new HEAD has a new snapshot commit");
    let builder = home.path().join("builder");
    fs_err::tokio::create_dir_all(&builder).await?;
    git(&builder, &["init", "-q", "--bare"]).await?;
    let held = serve(&replacement).await?;
    assert_eq!(held.address.ip(), Ipv4Addr::LOCALHOST, "the repository is exposed on loopback");
    let url = format!("git://127.0.0.1:{}/{}", held.address.port(), held.path);
    let fetched = stream::iter([(original.commit, parent), (replacement.commit, next)])
        .then(async |(commit, parent)| {
            let destination = format!("refs/tags/{commit}");
            let reference = format!("{SNAPSHOT_REFS}commits/{commit}:{destination}");
            git(&builder, &["fetch", "-q", "--depth=1", "--no-tags", &url, &reference]).await?;
            let facts = git(&builder, &["cat-file", "commit", &destination]).await?;
            Ok::<_, io::Error>((facts.lines().take(2).collect::<Vec<_>>().join("\n"), format!("tree {tree}\nparent {parent}")))
        })
        .try_collect::<Vec<_>>()
        .await?;
    let port = held.address.port();
    held.close().await?;
    let (observed, expected): (Vec<_>, Vec<_>) = fetched.into_iter().unzip();
    assert_eq!(observed, expected, "both commit-scoped refs remain fetchable and each exposes the native tree and parent");
    assert_matches!(
        TcpStream::connect(("127.0.0.1", port)).await,
        Err(refused) if refused.kind() == io::ErrorKind::ConnectionRefused,
        "the port is closed once the engine lets the daemon go"
    );
    Ok(())
}

#[tokio::test]
async fn repository_listeners_serve_their_own_refs_and_close_an_active_upload() -> Result<(), Box<dyn Error>> {
    let (home, folder) = repository().await?;
    let other = home.path().join("other");
    committed(&other).await?;
    wrote(&other, "root.txt", b"another repository\n").await?;
    git(&other, &["commit", "-qam", "another repository"]).await?;
    let cache = home.path().join("snapshots");
    let (taken, elsewhere) = tokio::try_join!(snapshot(&cache, &folder, Vec::new()), snapshot(&cache, &other, Vec::new())).map_err(Trial::from)?;
    let original = serve(&taken).await?;
    let first = original.address.port();
    original.close().await?;
    let (again, beside) = (serve(&taken).await?, serve(&elsewhere).await?);
    let query = async |server: &Server| {
        let url = format!("git://{}/{}", server.address, server.path);
        git(home.path(), &["ls-remote", &url, "HEAD"]).await
    };
    let heads = async {
        let (one, two) = tokio::try_join!(query(&again), query(&beside))?;
        Ok::<_, io::Error>([one, two])
    };
    let observed = timeout(Duration::from_secs(10), heads).await??;
    let first_head = git(&folder, &["rev-parse", "HEAD"]).await?;
    let second_head = git(&other, &["rev-parse", "HEAD"]).await?;
    let ports = ephemeral_ports().await?;
    assert_eq!(observed, [first_head, second_head].map(|head| format!("{head}\tHEAD")), "each active listener serves its own repository");
    assert_eq!(again.address.port(), first, "the same repository reuses its released port");
    assert_ne!(beside.address.port(), first, "two active listeners own distinct ports");
    assert!(ports.contains(&again.address.port()) && ports.contains(&beside.address.port()));

    let pending = async {
        let mut connection = TcpStream::connect(again.address).await?;
        let payload = format!("git-upload-pack /{}\0host={}\0\0version=2\0", again.path, again.address);
        connection.write_all(format!("{:04x}{payload}", payload.len() + 4).as_bytes()).await?;
        let mut line = [0; b"000eversion 2\n".len()];
        connection.read_exact(&mut line).await?;
        assert_eq!(&line, b"000eversion 2\n", "Git has started an upload and is awaiting negotiation");
        again.close().await?;
        tokio::io::copy(&mut connection, &mut tokio::io::sink()).await.map(drop)
    };
    timeout(Duration::from_secs(10), pending).await??;
    beside.close().await?;
    Ok(())
}

#[tokio::test]
async fn a_folder_outside_git_is_taken_under_its_ignore_files_into_a_repository_the_engine_keeps() -> Result<(), Box<dyn Error>> {
    let (engine, home) = (TempDir::new()?, TempDir::new()?);
    let (folder, copy) = (home.path().join("folder"), home.path().join("copy"));
    stream::iter([&folder, &copy])
        .then(async |root| {
            stream::iter([("apps/web/index.js", "console.log('web')\n"), ("apps/web/debug.log", "ignored\n"), (".gitignore", "*.log\n"), ("root.txt", "root\n")])
                .then(|(path, bytes)| wrote(root, path, bytes.as_bytes()))
                .try_collect::<()>()
                .await?;
            Ok::<(), io::Error>(())
        })
        .try_collect::<()>()
        .await?;
    git(&copy, &["init", "-q"]).await?;
    git(&copy, &["add", "-A"]).await?;
    let want = git(&copy, &["write-tree"]).await?;
    let taken = snapshot(&engine.path().join(".zirbana/snapshots"), &folder, Vec::new()).await.map_err(Trial::from)?;
    let walked = git(&taken.repository, &["config", "core.worktree"]).await?;
    assert_eq!(
        (taken.tree.to_string(), taken.revision, fs_err::tokio::try_exists(folder.join(".git")).await?, walked),
        (want, None, false, fs_err::tokio::canonicalize(&folder).await?.display().to_string()),
        "a folder that is no Git repository gives the tree `git add -A` writes and no revision, gains no `.git`, and the repository the engine keeps names the folder"
    );
    Ok(())
}

#[rstest]
#[case::named_paths(&["web"], &["apps/web"])]
#[case::the_whole_folder(&[], &["apps"])]
#[tokio::test]
async fn a_folder_below_a_repository_s_root_takes_its_paths_inside_that_repository(#[case] pathspecs: &[&str], #[case] inside: &[&str]) -> Result<(), Box<dyn Error>> {
    let (home, folder) = repository().await?;
    staged_and_on_disk(&folder).await?;
    let want = oracle(&folder, inside).await?;
    let cache = home.path().join("snapshots");
    let project = folder.join("apps");
    let taken = snapshot(&cache, &project, pathspecs.iter().map(|&pathspec| pathspec.to_owned()).collect()).await.map_err(Trial::from)?;
    assert_eq!(
        (taken.tree.to_string(), taken.revision.map(|revision| revision.to_string()), taken.prefix.display().to_string()),
        (want, Some(git(&folder, &["rev-parse", "HEAD"]).await?), "apps".to_owned()),
        "the folder `apps` of a repository takes {pathspecs:?} as {inside:?} of that repository's tree at its HEAD, never walked as a folder outside Git"
    );

    let scoped_tree = git_tree(&folder, &home.path().join("selected-index"), inside.iter().copied()).await?;
    let before = index(&folder).await?;
    let refs = git(&folder, &["for-each-ref", "--format=%(objectname) %(refname)"]).await?;
    let working = WorkingTree::capture(&cache, &project).await.map_err(Trial::from)?;
    wrote(&project, "web/index.js", b"console.log('edit after capture')\n").await?;
    wrote(&project, "web/package.json", b"{\"name\":\"edit-after-capture\"}\n").await?;
    let captured_manifest = working.closure_files().await?.get("web/package.json").map(Vec::as_slice);
    assert_eq!(captured_manifest, Some(b"{\"name\":\"web\",\"staged\":false}\n".as_slice()), "closure resolution reads the captured working-tree manifest relative to the project");
    let inputs = match pathspecs {
        [] => [""].as_slice(),
        paths => paths,
    };
    let build = working.scoped(inputs.iter().map(PathBuf::from).collect()).await.map_err(Trial::from)?;
    let server = serve(&build).await?;
    let reference = format!("{SNAPSHOT_REFS}commits/{}", build.commit);
    let storage = build.repository.clone();
    assert_eq!(build.prefix, Path::new("apps"), "the build context is rooted at the project folder");
    drop((working, build));

    let builder = home.path().join("builder");
    fs_err::tokio::create_dir(&builder).await?;
    git(&builder, &["init", "-q", "--bare"]).await?;
    let url = format!("git://{}/{}", server.address, server.path);
    let fetched = timeout(Duration::from_secs(10), git(&builder, &["fetch", "-q", "--depth=1", "--no-tags", &url, &reference])).await;
    let stopped = server.close().await;
    fetched??;
    stopped?;
    let commit = git(&builder, &["cat-file", "commit", "FETCH_HEAD"]).await?;
    let ancestry = commit.lines().take_while(|line| !line.is_empty()).filter(|line| line.starts_with("tree ") || line.starts_with("parent ")).collect::<Vec<_>>();
    let expected = format!("tree {scoped_tree}");
    assert_eq!(ancestry, [expected.as_str()], "the shallow client fetches a parentless private build commit with the captured inputs");
    assert_eq!(index(&folder).await?, before, "the checkout's index survives the build capture and fetch");
    assert_eq!(git(&folder, &["for-each-ref", "--format=%(objectname) %(refname)"]).await?, refs, "the build commit leaves no ref in the checkout");
    assert!(!fs_err::tokio::try_exists(storage).await?, "closing the last listener releases the build's temporary object store");
    Ok(())
}

#[rstest]
#[case::listening_on_loopback(Ipv4Addr::LOCALHOST, true)]
#[case::listening_on_every_address(Ipv4Addr::UNSPECIFIED, true)]
#[case::bound_and_not_yet_listening(Ipv4Addr::LOCALHOST, false)]
#[tokio::test]
async fn a_repository_does_not_share_a_port_with_a_socket_using_reuseport(#[case] address: Ipv4Addr, #[case] listening: bool) -> Result<(), Box<dyn Error>> {
    let home = TempDir::new()?;
    committed(home.path()).await?;
    let taken = snapshot(&home.path().join(".zirbana/snapshots"), home.path(), Vec::new()).await.map_err(Trial::from)?;
    let original = serve(&taken).await?;
    let drawn = original.address.port();
    original.close().await?;
    let socket = TcpSocket::new_v4()?;
    socket.set_reuseport(true)?;
    socket.bind((address, drawn).into())?;
    let holder = if listening { Either::Left(socket.listen(16)?) } else { Either::Right(socket) };
    let moved = serve(&taken).await?;
    let url = format!("git://127.0.0.1:{}/{}", moved.address.port(), moved.path);
    let listed = git(home.path(), &["ls-remote", &url, "HEAD"]).await?;
    assert_ne!(moved.address.port(), drawn, "socket on {address}:{drawn}, listening {listening}");
    assert!(ephemeral_ports().await?.contains(&moved.address.port()));
    assert_eq!(listed, format!("{}\tHEAD", git(home.path(), &["rev-parse", "HEAD"]).await?));
    moved.close().await?;
    drop(holder);
    Ok(())
}
