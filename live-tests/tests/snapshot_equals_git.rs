use core::assert_matches;
use core::error::Error;
use core::net::Ipv4Addr;
use core::time::Duration;
use std::fs::Permissions;
use std::io;
use std::os::unix::fs::PermissionsExt as _;
use std::path::Path;
use std::process::Stdio;

use fs_err::tokio::symlink;
use futures::future::Either;
use futures::{StreamExt as _, TryStreamExt as _, stream};
use rstest::rstest;
use tempfile::TempDir;
use tokio::io::AsyncWriteExt as _;
use tokio::net::{TcpListener, TcpSocket, TcpStream};
use tokio::process::Command;
use tokio::time::Instant;
use zirbana_docker::At;
use zirbana_image::{ChangedPath, ImageError, SNAPSHOTS, SnapshotRefusal, serve_repository, snapshot};

use crate::bases_build_an_app::Trial;

async fn git(folder: &Path, arguments: &[&str]) -> io::Result<String> {
    let output = Command::new("git").arg("-C").arg(folder).args(["-c", "commit.gpgSign=false", "-c", "core.hooksPath=/dev/null"]).args(arguments).stdin(Stdio::null()).output().await?;
    output.status.success().ok_or_else(|| io::Error::other(format!("git {arguments:?} ended with {}: {}", output.status, String::from_utf8_lossy(&output.stderr))))?;
    Ok(String::from_utf8_lossy(&output.stdout).trim_end().to_owned())
}

async fn next_ephemeral(port: u16) -> io::Result<Option<u16>> {
    let keys = cfg_select! {
        target_os = "macos" => ["net.inet.ip.portrange.first", "net.inet.ip.portrange.last"].as_slice(),
        target_os = "linux" => ["net.ipv4.ip_local_port_range"].as_slice(),
    };
    let output = Command::new("sysctl").arg("-n").args(keys).stdin(Stdio::null()).output().await?;
    output.status.success().ok_or_else(|| io::Error::other(format!("sysctl {keys:?} ended with {}: {}", output.status, String::from_utf8_lossy(&output.stderr))))?;
    let stated = String::from_utf8_lossy(&output.stdout);
    let bounds = stated.split_ascii_whitespace().map(str::parse::<u16>).collect::<Result<Vec<_>, _>>().map_err(io::Error::other)?;
    let [first, last] = <[_; 2]>::try_from(bounds).map_err(|_| io::Error::other(format!("sysctl {keys:?} states no first and last port: {stated}")))?;
    Ok((first..=last).contains(&port).then(|| if port == last { first } else { port + 1 }))
}

async fn wrote(folder: &Path, path: &str, bytes: &[u8]) -> io::Result<()> {
    let file = folder.join(path);
    fs_err::tokio::create_dir_all(file.parent().unwrap_or(folder)).await?;
    fs_err::tokio::write(file, bytes).await
}

async fn committed(folder: &Path) -> io::Result<()> {
    git(folder, &["init", "-q", "-b", "main"]).await?;
    git(folder, &["config", "user.name", "Trial"]).await?;
    git(folder, &["config", "user.email", "trial@example.com"]).await?;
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
    git(folder, &["add", "-A"]).await?;
    git(folder, &["commit", "-q", "-m", "base"]).await.map(drop)
}

async fn oracle(folder: &Path, pathspecs: &[&str]) -> io::Result<String> {
    let copy = TempDir::new()?;
    let index = copy.path().join("index");
    fs_err::tokio::copy(folder.join(".git/index"), &index).await?;
    let run = async |arguments: &[&str]| {
        let output = Command::new("git").arg("-C").arg(folder).args(arguments).env("GIT_INDEX_FILE", &index).stdin(Stdio::null()).output().await?;
        output.status.success().ok_or_else(|| io::Error::other(format!("git {arguments:?} ended with {}: {}", output.status, String::from_utf8_lossy(&output.stderr))))?;
        io::Result::Ok(String::from_utf8_lossy(&output.stdout).trim_end().to_owned())
    };
    run(&[&["add", "-A", "--"], pathspecs].concat()).await?;
    run(&["write-tree"]).await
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

#[expect(clippy::disallowed_methods, reason = "The daemon serves the origin to every snapshot the case takes after this returns, so it lives as long as the case's runtime, which ends it")]
async fn reachable(origin: &Path) -> io::Result<String> {
    let taken = snapshot(origin, origin, Vec::new()).await.map_err(Trial::from).map_err(io::Error::other)?;
    let held = Box::leak(Box::new(serve_repository(&taken).await.map_err(io::Error::other)?));
    Ok(format!("git://127.0.0.1:{}/{}", held.port, held.path))
}

#[expect(clippy::disallowed_methods, reason = "The listener answers every request the case's snapshot sends after this returns, so it lives as long as the case's runtime, which ends it")]
async fn challenging() -> io::Result<String> {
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
    Box::leak(Box::new(tokio::spawn(answered(listener))));
    Ok(format!("http://127.0.0.1:{port}/origin.git"))
}

async fn submodule_from(folder: &Path, url: Option<&str>) -> io::Result<()> {
    let origin = folder.join("../origin");
    fs_err::tokio::create_dir_all(&origin).await?;
    committed(&origin).await?;
    let first = git(&origin, &["rev-parse", "HEAD"]).await?;
    wrote(&origin, "root.txt", b"second\n").await?;
    git(&origin, &["commit", "-q", "-am", "second"]).await?;
    let url = match url {
        Some(url) => url.to_owned(),
        None => reachable(&origin).await?,
    };
    git(folder, &["-c", "protocol.file.allow=always", "submodule", "add", "-q", "../origin", "apps/sub"]).await?;
    git(folder, &["config", "-f", ".gitmodules", "submodule.apps/sub.url", &url]).await?;
    git(&folder.join("apps/sub"), &["checkout", "-q", &first]).await?;
    git(folder, &["commit", "-q", "-am", "submodule"]).await?;
    git(&folder.join("apps/sub"), &["checkout", "-q", "main"]).await.map(drop)
}

async fn submodule_moved(folder: &Path) -> io::Result<()> { submodule_from(folder, None).await }

async fn submodule_staged(folder: &Path) -> io::Result<()> {
    submodule_moved(folder).await?;
    git(folder, &["add", "apps/sub"]).await.map(drop)
}

async fn submodule_moved_under_diff_ignore(folder: &Path) -> io::Result<()> {
    submodule_moved(folder).await?;
    git(folder, &["config", "diff.ignoreSubmodules", "all"]).await.map(drop)
}

async fn submodule_ignored_in_gitmodules(folder: &Path) -> io::Result<()> {
    submodule_moved(folder).await?;
    git(folder, &["config", "-f", ".gitmodules", "submodule.apps/sub.ignore", "all"]).await.map(drop)
}

async fn submodule_dirty(folder: &Path) -> io::Result<()> {
    submodule_moved(folder).await?;
    wrote(folder, "apps/sub/root.txt", b"uncommitted\n").await
}

async fn submodule_untracked(folder: &Path) -> io::Result<()> {
    submodule_moved(folder).await?;
    wrote(folder, "apps/sub/new.txt", b"untracked\n").await
}

async fn submodule_nested(folder: &Path) -> io::Result<()> {
    let (inner, origin) = (folder.join("../inner"), folder.join("../origin"));
    stream::iter([&inner, &origin])
        .then(async |repository| {
            fs_err::tokio::create_dir_all(repository).await?;
            committed(repository).await
        })
        .try_collect::<()>()
        .await?;
    let url = reachable(&origin).await?;
    git(&origin, &["-c", "protocol.file.allow=always", "submodule", "add", "-q", "../inner", "inner"]).await?;
    git(&origin, &["config", "-f", ".gitmodules", "submodule.inner.url", "git@example.invalid:inner.git"]).await?;
    git(&origin, &["commit", "-q", "-am", "inner"]).await?;
    git(folder, &["-c", "protocol.file.allow=always", "submodule", "add", "-q", "../origin", "apps/sub"]).await?;
    git(folder, &["config", "-f", ".gitmodules", "submodule.apps/sub.url", &url]).await?;
    git(folder, &["commit", "-q", "-am", "submodule"]).await.map(drop)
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
    let merged = Command::new("git").arg("-C").arg(folder).args(["merge", "-q", "other"]).stdin(Stdio::null()).stdout(Stdio::null()).status().await?;
    (merged.code() == Some(1)).ok_or_else(|| io::Error::other(format!("the merge of `{path}` ended with {merged}, where a conflict ends it with 1")))
}

async fn large_file_outside(folder: &Path) -> io::Result<()> {
    git(folder, &["config", "filter.lfs.clean", "git-lfs clean -- %f"]).await?;
    git(folder, &["config", "filter.lfs.required", "true"]).await?;
    wrote(folder, ".gitattributes", b"*.bin filter=lfs diff=lfs merge=lfs -text\n").await?;
    wrote(folder, "data.bin", &[7; 4096]).await?;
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
#[case::submodule_moved(submodule_moved, &["apps"])]
#[case::submodule_staged(submodule_staged, &["apps"])]
#[case::submodule_moved_under_diff_ignore(submodule_moved_under_diff_ignore, &["apps"])]
#[case::submodule_ignored_in_gitmodules(submodule_ignored_in_gitmodules, &[])]
#[case::conflict_inside(async |folder: &Path| conflicted(folder, "apps/web/index.js").await, &["apps"])]
#[case::large_file_outside(large_file_outside, &["apps"])]
#[case::two_paths(staged_and_on_disk, &["apps/web", "libs"])]
#[tokio::test]
async fn a_snapshot_is_the_tree_git_writes_from_a_copy_of_the_index(#[case] changed: impl AsyncFn(&Path) -> io::Result<()>, #[case] pathspecs: &[&str]) -> Result<(), Box<dyn Error>> {
    let home = TempDir::new()?;
    let folder = home.path().join("repository");
    fs_err::tokio::create_dir_all(&folder).await?;
    committed(&folder).await?;
    changed(&folder).await?;
    let (before, want) = (index(&folder).await?, oracle(&folder, pathspecs).await?);
    let head = git(&folder, &["rev-parse", "HEAD"]).await?;
    let taken = snapshot(home.path(), &folder, pathspecs.iter().map(|&pathspec| pathspec.to_owned()).collect()).await.map_err(Trial::from)?;
    assert_eq!(taken.tree.to_string(), want, "the tree of `git add -A -- {pathspecs:?}` from a copied index");
    assert_eq!(index(&folder).await?, before, "the user's index is untouched");
    assert_ne!(want, git(&folder, &["rev-parse", "HEAD:"]).await?, "the case changed what a build reads");
    let named = git(&folder, &["rev-parse", &format!("{SNAPSHOTS}{want}")]).await?;
    let parent = git(&folder, &["rev-parse", &format!("{named}^")]).await?;
    let tree = git(&folder, &["rev-parse", &format!("{named}^{{tree}}")]).await?;
    let author = git(&folder, &["log", "-1", "--format=%an <%ae>", &named]).await?;
    assert_eq!(
        (named, parent, tree, author),
        (taken.commit.to_string(), head, want, "Trial <trial@example.com>".to_owned()),
        "the ref names a commit of the tree whose parent is HEAD and whose author is this computer's"
    );
    Ok(())
}

#[tokio::test]
async fn a_second_snapshot_of_one_tree_names_the_first_commit() -> Result<(), Box<dyn Error>> {
    let home = TempDir::new()?;
    committed(home.path()).await?;
    staged_and_on_disk(home.path()).await?;
    let first = snapshot(home.path(), home.path(), vec!["apps".to_owned()]).await.map_err(Trial::from)?;
    tokio::time::sleep(Duration::from_millis(1100)).await;
    let second = snapshot(home.path(), home.path(), vec!["apps".to_owned()]).await.map_err(Trial::from)?;
    assert_eq!((second.tree, second.commit), (first.tree, first.commit), "BuildKit keys a Git source by its commit, so one tree keeps one commit while HEAD stays");
    Ok(())
}

#[tokio::test]
async fn a_snapshot_states_head_and_each_path_it_takes_from_the_index_or_the_disk_with_its_size() -> Result<(), Box<dyn Error>> {
    let home = TempDir::new()?;
    committed(home.path()).await?;
    staged_and_on_disk(home.path()).await?;
    let taken = snapshot(home.path(), home.path(), vec!["apps".to_owned()]).await.map_err(Trial::from)?;
    let entered = taken.entered.iter().map(|(path, &entered)| (path.to_string(), entered)).collect::<Vec<_>>();
    assert_eq!(
        (taken.revision.map(|revision| revision.to_string()), taken.epoch.as_second().to_string(), entered),
        (
            Some(git(home.path(), &["rev-parse", "HEAD"]).await?),
            git(home.path(), &["log", "-1", "--format=%ct", "HEAD"]).await?,
            [("apps/web/index.js", 31), ("apps/web/new.js", 10), ("apps/web/package.json", 30), ("root.txt", 15)].map(|(path, size)| (path.to_owned(), ChangedPath::Blob { size })).to_vec()
        ),
        "a build's epoch is HEAD's committer time, and `plan` states HEAD and each file a build reads from the index or the disk with its size, the disk's over the index's, and \
         no ignored file or change of the disk outside the paths"
    );
    Ok(())
}

#[rstest]
#[case::staged(submodule_staged)]
#[case::on_disk(submodule_moved)]
#[tokio::test]
async fn a_snapshot_states_a_moved_submodule_by_the_commit_it_takes(#[case] moved: impl AsyncFn(&Path) -> io::Result<()>) -> Result<(), Box<dyn Error>> {
    let home = TempDir::new()?;
    let folder = home.path().join("repository");
    fs_err::tokio::create_dir_all(&folder).await?;
    committed(&folder).await?;
    moved(&folder).await?;
    let taken = snapshot(home.path(), &folder, vec!["apps".to_owned()]).await.map_err(Trial::from)?;
    let checked_out = git(&folder.join("apps/sub"), &["rev-parse", "HEAD"]).await?;
    assert_eq!(
        taken.entered.iter().map(|(path, &entered)| (path.to_string(), entered)).collect::<Vec<_>>(),
        [("apps/sub".to_owned(), ChangedPath::Commit { id: checked_out.parse()? })],
        "`plan` states a submodule a build takes at another commit by that commit, whose object the superproject does not hold"
    );
    Ok(())
}

#[rstest]
#[case::inside(&["apps"], None, true)]
#[case::outside_of_no_reachable_remote(&["libs"], Some("../origin"), false)]
#[tokio::test]
async fn a_snapshot_states_whether_its_paths_hold_a_submodule(#[case] pathspecs: &[&str], #[case] url: Option<&str>, #[case] held: bool) -> Result<(), Box<dyn Error>> {
    let home = TempDir::new()?;
    let folder = home.path().join("repository");
    fs_err::tokio::create_dir_all(&folder).await?;
    committed(&folder).await?;
    submodule_from(&folder, url).await?;
    let taken = snapshot(home.path(), &folder, pathspecs.iter().map(|&pathspec| pathspec.to_owned()).collect()).await;
    assert_matches!(
     taken,
     Ok(taken) if taken.submodules == held,
     "a submodule at `apps/sub` of {url:?}, the case's served origin where none, lies inside {pathspecs:?}: {held}, and one outside them is refused by no snapshot"
    );
    Ok(())
}

#[tokio::test]
async fn a_clean_tree_names_head() -> Result<(), Box<dyn Error>> {
    let home = TempDir::new()?;
    committed(home.path()).await?;
    wrote(home.path(), "notes/outside.txt", b"outside every path\n").await?;
    let taken = snapshot(home.path(), home.path(), vec!["apps".to_owned()]).await.map_err(Trial::from)?;
    let (head, tree) = (git(home.path(), &["rev-parse", "HEAD"]).await?, git(home.path(), &["rev-parse", "HEAD:"]).await?);
    let named = git(home.path(), &["rev-parse", &format!("{SNAPSHOTS}{tree}")]).await?;
    assert_eq!((taken.tree.to_string(), taken.commit.to_string(), named), (tree, head.clone(), head), "a clean tree's ref points at HEAD, and a file outside every path is never read");
    Ok(())
}

#[tokio::test]
async fn a_laptop_s_uncommitted_work_and_a_shallow_clone_of_it_committed_give_one_tree() -> Result<(), Box<dyn Error>> {
    let home = TempDir::new()?;
    let (laptop, pushed, ci) = (home.path().join("laptop"), home.path().join("pushed"), home.path().join("ci"));
    fs_err::tokio::create_dir_all(&laptop).await?;
    committed(&laptop).await?;
    wrote(&laptop, "libs/x/lib.js", b"export const x = 1\n// one\n").await?;
    git(&laptop, &["commit", "-q", "-am", "second"]).await?;
    git(home.path(), &["clone", "-q", "--bare", "laptop", "origin.git"]).await?;
    staged_and_on_disk(&laptop).await?;
    let work = snapshot(home.path(), &laptop, Vec::new()).await.map_err(Trial::from)?;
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
    let clean = snapshot(home.path(), &ci, Vec::new()).await.map_err(Trial::from)?;
    assert_eq!(git(&ci, &["rev-parse", "--is-shallow-repository"]).await?, "true", "the CI clone is shallow");
    assert_eq!(work.tree, clean.tree, "uncommitted work on a laptop and that work committed in a shallow clone give one tree id");
    assert_eq!(clean.commit.to_string(), git(&ci, &["rev-parse", "HEAD"]).await?, "a clean clone's snapshot is its HEAD");
    Ok(())
}

#[tokio::test]
async fn a_snapshot_limited_by_pathspecs_gives_each_app_s_paths_the_subtrees_a_full_one_gives() -> Result<(), Box<dyn Error>> {
    const FILES: usize = 20_000;
    const PATHS: [&str; 3] = ["apps/web", "libs/x", "root.txt"];
    let home = TempDir::new()?;
    committed(home.path()).await?;
    stream::iter(0..FILES).then(async |file| wrote(home.path(), &format!("vendor/{}/{file}.txt", file % 100), file.to_string().as_bytes()).await).try_collect::<()>().await?;
    git(home.path(), &["add", "-A"]).await?;
    git(home.path(), &["commit", "-q", "-m", "vendor"]).await?;
    staged_and_on_disk(home.path()).await?;
    wrote(home.path(), "notes/large.txt", &vec![b'n'; 1 << 20]).await?;
    let started = Instant::now();
    let limited = snapshot(home.path(), home.path(), PATHS.map(str::to_owned).to_vec()).await.map_err(Trial::from)?;
    let (limited_time, started) = (started.elapsed(), Instant::now());
    let full = snapshot(home.path(), home.path(), Vec::new()).await.map_err(Trial::from)?;
    let took = format!("a snapshot over {FILES} files: limited to {} in {:.3} s, whole in {:.3} s\n", PATHS.join(", "), limited_time.as_secs_f64(), started.elapsed().as_secs_f64());
    tokio::io::stdout().write_all(took.as_bytes()).await?;
    stream::iter(PATHS)
        .then(async |path| {
            let (one, other) = (git(home.path(), &["rev-parse", &format!("{}:{path}", limited.tree)]).await?, git(home.path(), &["rev-parse", &format!("{}:{path}", full.tree)]).await?);
            assert_eq!(one, other, "`{path}` holds one id in the limited and the whole snapshot");
            Ok::<(), io::Error>(())
        })
        .try_collect::<()>()
        .await?;
    let outside = git(home.path(), &["ls-tree", "--name-only", &limited.tree.to_string(), "notes"]).await?;
    assert_eq!(
        (outside.as_str(), git(home.path(), &["ls-tree", "--name-only", &full.tree.to_string(), "notes"]).await?.as_str()),
        ("", "notes"),
        "a file outside every app's paths enters the whole snapshot alone"
    );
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
        submodule_dirty(folder).await?;
        git(folder, &["config", "diff.ignoreSubmodules", "all"]).await.map(drop)
    },
    "apps/sub",
    SnapshotRefusal::Unclean
)]
#[case::submodule_dirty_ignored_by_its_own_setting(
    async |folder: &Path| {
        submodule_dirty(folder).await?;
        git(folder, &["config", "submodule.apps/sub.ignore", "dirty"]).await.map(drop)
    },
    "apps/sub",
    SnapshotRefusal::Unclean
)]
#[case::submodule_relative(async |folder: &Path| submodule_from(folder, Some("../origin")).await, "apps/sub", SnapshotRefusal::Unreached)]
#[case::submodule_over_ssh(async |folder: &Path| submodule_from(folder, Some("git@example.invalid:origin.git")).await, "apps/sub", SnapshotRefusal::Unreached)]
#[case::submodule_asking_a_credential(async |folder: &Path| submodule_from(folder, Some(&challenging().await?)).await, "apps/sub", SnapshotRefusal::Unreached)]
#[case::submodule_nested_over_ssh(submodule_nested, "apps/sub/inner", SnapshotRefusal::Unreached)]
#[case::submodule_url_holding_nul(submodule_url_holding_nul, "apps/sub", SnapshotRefusal::Nul)]
#[case::unmerged_outside(async |folder: &Path| conflicted(folder, "libs/x/lib.js").await, "libs/x/lib.js", SnapshotRefusal::Unmerged)]
#[tokio::test]
async fn a_path_no_builder_can_take_is_refused_by_name(#[case] changed: impl AsyncFn(&Path) -> io::Result<()>, #[case] named: &str, #[case] reason: SnapshotRefusal) -> Result<(), Box<dyn Error>> {
    let home = TempDir::new()?;
    let folder = home.path().join("repository");
    fs_err::tokio::create_dir_all(&folder).await?;
    committed(&folder).await?;
    changed(&folder).await?;
    let taken = snapshot(home.path(), &folder, vec!["apps".to_owned()]).await;
    assert_matches!(
        &taken,
        Err(failures) if matches!(
            failures.split_first(),
            (ImageError::Unsnapped { refused }, []) if refused.iter().map(|(path, refusal)| (path.to_string(), *refusal)).eq([(named.to_owned(), reason)])
        ),
        "`{named}` alone is refused, as {reason:?}"
    );
    Ok(())
}

#[tokio::test]
async fn a_submodule_remote_no_connection_reaches_fails_the_snapshot_with_the_command_git_ran() -> Result<(), Box<dyn Error>> {
    let home = TempDir::new()?;
    let folder = home.path().join("repository");
    fs_err::tokio::create_dir_all(&folder).await?;
    committed(&folder).await?;
    let closed = TcpSocket::new_v4()?;
    closed.bind((Ipv4Addr::LOCALHOST, 0).into())?;
    let url = format!("http://127.0.0.1:{}/origin.git", closed.local_addr()?.port());
    submodule_from(&folder, Some(&url)).await?;
    let taken = snapshot(home.path(), &folder, vec!["apps".to_owned()]).await;
    assert_matches!(
        &taken,
        Err(failures) if matches!(failures.split_first(), (ImageError::Exited { at: At::Here, command, status: _, said: _ }, []) if command.ends_with(&format!(r#""ls-remote" "{url}" "HEAD""#))),
        "a remote whose port refuses the connection fails the snapshot with `git ls-remote {url} HEAD` and what Git said, never a refusal that blames the remote"
    );
    Ok(())
}

#[tokio::test]
async fn git_daemon_serves_the_snapshot_s_ref_on_loopback_while_held() -> Result<(), Box<dyn Error>> {
    let home = TempDir::new()?;
    let folder = home.path().join("repository");
    fs_err::tokio::create_dir_all(&folder).await?;
    committed(&folder).await?;
    staged_and_on_disk(&folder).await?;
    let taken = snapshot(home.path(), &folder, vec!["apps".to_owned()]).await.map_err(Trial::from)?;
    let builder = home.path().join("builder");
    fs_err::tokio::create_dir_all(&builder).await?;
    git(&builder, &["init", "-q", "--bare"]).await?;
    let held = serve_repository(&taken).await?;
    let reference = format!("{SNAPSHOTS}{}", taken.tree);
    let url = format!("git://127.0.0.1:{}/{}", held.port, held.path);
    git(&builder, &["fetch", "-q", "--depth=1", "--no-tags", &url, &format!("{reference}:refs/tags/{reference}")]).await?;
    let fetched = (git(&builder, &["rev-parse", &format!("refs/tags/{reference}")]).await?, git(&builder, &["rev-parse", &format!("refs/tags/{reference}^{{tree}}")]).await?);
    assert_eq!(fetched, (taken.commit.to_string(), taken.tree.to_string()), "the builder holds the snapshot's commit and tree, fetched from the loopback port");
    let port = held.port;
    drop(held);
    tokio::time::sleep(Duration::from_millis(100)).await;
    assert_matches!(
        TcpStream::connect(("127.0.0.1", port)).await,
        Err(refused) if refused.kind() == io::ErrorKind::ConnectionRefused,
        "the port is closed once the engine lets the daemon go"
    );
    Ok(())
}

#[tokio::test]
async fn one_repository_keeps_one_port_across_commands_and_a_second_command_at_once_takes_the_next() -> Result<(), Box<dyn Error>> {
    let home = TempDir::new()?;
    committed(home.path()).await?;
    let taken = snapshot(home.path(), home.path(), Vec::new()).await.map_err(Trial::from)?;
    let first = serve_repository(&taken).await?.port;
    tokio::time::sleep(Duration::from_millis(100)).await;
    let (again, beside) = (serve_repository(&taken).await?, serve_repository(&taken).await?);
    let url = format!("git://127.0.0.1:{}/{}", beside.port, beside.path);
    let listed = git(home.path(), &["ls-remote", &url, &format!("{SNAPSHOTS}{}", taken.tree)]).await?;
    let next = next_ephemeral(first).await?;
    assert_eq!(
        (again.port, Some(beside.port), listed),
        (first, next, format!("{}\t{SNAPSHOTS}{}", taken.commit, taken.tree)),
        "a later command serves the repository on its port {first} again, and a second command while the first holds it serves it alone on {next:?}, the system's next ephemeral port"
    );
    Ok(())
}

#[tokio::test]
async fn a_file_taken_from_the_disk_states_the_size_of_the_blob_git_stores() -> Result<(), Box<dyn Error>> {
    let home = TempDir::new()?;
    committed(home.path()).await?;
    crlf_under_autocrlf(home.path()).await?;
    let taken = snapshot(home.path(), home.path(), vec!["apps".to_owned()]).await.map_err(Trial::from)?;
    let entered = taken.entered.iter().map(|(path, &entered)| (path.to_string(), entered)).collect::<Vec<_>>();
    assert_eq!(
        entered,
        [("apps/web/index.js", 8), ("apps/web/new.js", 6)].map(|(path, size)| (path.to_owned(), ChangedPath::Blob { size })).to_vec(),
        "a file whose clean filter drops its carriage returns states the size of the blob a build reads, not its size on disk"
    );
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
    let taken = snapshot(engine.path(), &folder, Vec::new()).await.map_err(Trial::from)?;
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
    let home = TempDir::new()?;
    let folder = home.path().join("repository");
    fs_err::tokio::create_dir_all(&folder).await?;
    committed(&folder).await?;
    staged_and_on_disk(&folder).await?;
    let want = oracle(&folder, inside).await?;
    let taken = snapshot(home.path(), &folder.join("apps"), pathspecs.iter().map(|&pathspec| pathspec.to_owned()).collect()).await.map_err(Trial::from)?;
    assert_eq!(
        (taken.tree.to_string(), taken.revision.map(|revision| revision.to_string()), taken.prefix.display().to_string()),
        (want, Some(git(&folder, &["rev-parse", "HEAD"]).await?), "apps".to_owned()),
        "the folder `apps` of a repository takes {pathspecs:?} as {inside:?} of that repository's tree at its HEAD, never walked as a folder outside Git"
    );
    Ok(())
}

#[rstest]
#[case::listening_on_loopback(Ipv4Addr::LOCALHOST, true)]
#[case::listening_on_every_address(Ipv4Addr::UNSPECIFIED, true)]
#[case::bound_and_not_yet_listening(Ipv4Addr::LOCALHOST, false)]
#[tokio::test]
async fn a_port_another_socket_holds_under_so_reuseport_passes_the_repository_to_the_next_port_of_the_range(#[case] address: Ipv4Addr, #[case] listening: bool) -> Result<(), Box<dyn Error>> {
    let home = TempDir::new()?;
    committed(home.path()).await?;
    let taken = snapshot(home.path(), home.path(), Vec::new()).await.map_err(Trial::from)?;
    let drawn = serve_repository(&taken).await?.port;
    tokio::time::sleep(Duration::from_millis(100)).await;
    let socket = TcpSocket::new_v4()?;
    socket.set_reuseport(true)?;
    socket.bind((address, drawn).into())?;
    let holder = if listening { Either::Left(socket.listen(16)?) } else { Either::Right(socket) };
    let moved = serve_repository(&taken).await?;
    let url = format!("git://127.0.0.1:{}/{}", moved.port, moved.path);
    let listed = git(home.path(), &["ls-remote", &url, &format!("{SNAPSHOTS}{}", taken.tree)]).await?;
    drop(holder);
    let next = next_ephemeral(drawn).await?;
    assert_eq!(
        (Some(moved.port), listed),
        (next, format!("{}\t{SNAPSHOTS}{}", taken.commit, taken.tree)),
        "a socket on {address}:{drawn} under `SO_REUSEPORT` (listening: {listening}) shares no port with a repository, which serves its ref alone on {next:?}, the system's next ephemeral port"
    );
    Ok(())
}
