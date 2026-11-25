//! Trials 26, 27, and 31 of `docs/ARCHITECTURE.md` section 09 over the Git driver, with the Git program of this computer as the oracle: a
//! snapshot's tree is the tree `git add -A -- <pathspec>` writes from a copy of the index, the user's index stays as it was, its ref and commit
//! keep HEAD as decision 358 states, a laptop's uncommitted work and a shallow clone of that work committed give one tree, a snapshot limited
//! by pathspecs gives each app's paths the subtrees a full one gives, and `git daemon` serves its ref on loopback for as long as the engine
//! holds it (slice S7 of `docs/research/phase-07-plan.md`, decision 354, and `docs/DESIGN.md` section 09.1). A path under large-file storage,
//! a submodule holding uncommitted work or named by a remote no builder reaches inside the paths, and an unmerged path outside them, which
//! Git writes no tree of, are refused by name.
//!
//! Each repository sits under a temporary folder of its case, removed on every path out, and reads this computer's Git configuration as the
//! driver does, so the oracle and the driver read one configuration. The large-file case runs `git-lfs`, which GitHub's runner images hold.

use core::assert_matches;
use core::time::Duration;
use std::fs::Permissions;
use std::io;
use std::os::unix::fs::PermissionsExt as _;
use std::path::Path;
use std::process::Stdio;

use fs_err::tokio::symlink;
use rstest::rstest;
use tempfile::TempDir;
use tokio::io::AsyncWriteExt as _;
use tokio::net::TcpStream;
use tokio::process::Command;
use tokio::time::Instant;
use zirbana_drivers::git::{Entered, SNAPSHOTS, Unbuilt, Unsnapped, served, snapshot};

type Failure = Box<dyn core::error::Error>;

/// What `git <arguments>` printed in `folder`, trimmed, with commits unsigned and no hook run, or its exit as an error.
async fn git(folder: &Path, arguments: &[&str]) -> io::Result<String> {
    let output = Command::new("git").arg("-C").arg(folder).args(["-c", "commit.gpgSign=false", "-c", "core.hooksPath=/dev/null"]).args(arguments).stdin(Stdio::null()).output().await?;
    output.status.success().ok_or_else(|| io::Error::other(format!("git {arguments:?} ended with {}: {}", output.status, String::from_utf8_lossy(&output.stderr))))?;
    Ok(String::from_utf8_lossy(&output.stdout).trim_end().to_owned())
}

/// Writes `bytes` at `path` under `folder`, its parents made.
async fn wrote(folder: &Path, path: &str, bytes: &[u8]) -> io::Result<()> {
    let file = folder.join(path);
    fs_err::tokio::create_dir_all(file.parent().unwrap_or(folder)).await?;
    fs_err::tokio::write(file, bytes).await
}

/// A repository of one commit: two apps' files, a library outside both, root files, and an ignore file for `*.log`, under `user.name` `Trial`.
async fn committed(folder: &Path) -> io::Result<()> {
    git(folder, &["init", "-q", "-b", "main"]).await?;
    git(folder, &["config", "user.name", "Trial"]).await?;
    git(folder, &["config", "user.email", "trial@example.com"]).await?;
    for (path, bytes) in [
        ("apps/web/index.js", "console.log('web')\n"),
        ("apps/web/package.json", "{\"name\":\"web\"}\n"),
        ("apps/api/main.py", "print('api')\n"),
        ("libs/x/lib.js", "export const x = 1\n"),
        ("root.txt", "root\n"),
        (".gitignore", "*.log\n"),
    ] {
        wrote(folder, path, bytes.as_bytes()).await?;
    }
    git(folder, &["add", "-A"]).await?;
    git(folder, &["commit", "-q", "-m", "base"]).await.map(drop)
}

/// The tree `git add -A -- <pathspecs>` then `git write-tree` write from a copy of `folder`'s index, the oracle of decision 354.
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

/// The bytes of `folder`'s own index, which a snapshot leaves as it found them.
async fn index(folder: &Path) -> io::Result<Vec<u8>> { fs_err::tokio::read(folder.join(".git/index")).await }

/// Changes inside and outside `apps`, staged and on disk alone, as trial 26's probe held them (`research/behind/plan-07-build.md` row 13).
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

/// A file removed on disk inside `apps`, one removed from the index alone outside it, and one renamed inside.
async fn removed(folder: &Path) -> io::Result<()> {
    fs_err::tokio::remove_file(folder.join("apps/web/index.js")).await?;
    git(folder, &["rm", "-q", "--cached", "libs/x/lib.js"]).await?;
    fs_err::tokio::rename(folder.join("apps/api/main.py"), folder.join("apps/api/app.py")).await
}

/// `core.autocrlf` on, with a changed file and a new one written with CRLF line endings.
async fn crlf_under_autocrlf(folder: &Path) -> io::Result<()> {
    git(folder, &["config", "core.autocrlf", "true"]).await?;
    wrote(folder, "apps/web/index.js", b"one\r\ntwo\r\n").await?;
    wrote(folder, "apps/web/new.js", b"three\r\n").await
}

/// `text=auto` from a new `.gitattributes` inside `apps`, with a CRLF file it normalizes and a binary file it leaves.
async fn crlf_under_text_auto(folder: &Path) -> io::Result<()> {
    wrote(folder, "apps/.gitattributes", b"* text=auto\n").await?;
    wrote(folder, "apps/web/index.js", b"one\r\ntwo\r\n").await?;
    wrote(folder, "apps/web/blob.bin", b"\0\r\n\x01").await
}

/// A clean filter of this repository's configuration that writes each letter in upper case, for `*.up` files.
async fn clean_filter(folder: &Path) -> io::Result<()> {
    git(folder, &["config", "filter.upper.clean", "tr a-z A-Z"]).await?;
    wrote(folder, ".gitattributes", b"*.up filter=upper\n").await?;
    wrote(folder, "apps/web/shout.up", b"quiet words\n").await
}

/// A new link, and a tracked file replaced by a link.
async fn links(folder: &Path) -> io::Result<()> {
    symlink("../../root.txt", folder.join("apps/web/root")).await?;
    fs_err::tokio::remove_file(folder.join("apps/web/package.json")).await?;
    symlink("index.js", folder.join("apps/web/package.json")).await
}

/// The executable bit set on a tracked file and on a new one.
async fn executable(folder: &Path) -> io::Result<()> {
    fs_err::tokio::set_permissions(folder.join("apps/web/index.js"), Permissions::from_mode(0o755)).await?;
    wrote(folder, "apps/web/run.sh", b"#!/bin/sh\n").await?;
    fs_err::tokio::set_permissions(folder.join("apps/web/run.sh"), Permissions::from_mode(0o755)).await
}

/// Without `core.fileMode`, the executable bit set on a changed tracked file and on a new one, which Git takes from the index, or leaves off.
async fn executable_without_file_mode(folder: &Path) -> io::Result<()> {
    git(folder, &["config", "core.fileMode", "false"]).await?;
    wrote(folder, "apps/web/index.js", b"console.log('changed')\n").await?;
    executable(folder).await
}

/// Without `core.symlinks`, a committed link checked out as a regular file of its target, whose target changes on disk.
async fn link_without_symlinks(folder: &Path) -> io::Result<()> {
    symlink("../../root.txt", folder.join("apps/web/root")).await?;
    git(folder, &["add", "apps/web/root"]).await?;
    git(folder, &["commit", "-q", "-m", "link"]).await?;
    git(folder, &["config", "core.symlinks", "false"]).await?;
    fs_err::tokio::remove_file(folder.join("apps/web/root")).await?;
    wrote(folder, "apps/web/root", b"../../libs/x/lib.js").await
}

/// A submodule at `apps/sub` whose `.gitmodules` names `url`, committed at its origin's first commit, then checked out at its second, which
/// `git submodule add` reads from the folder beside the superproject.
async fn submodule_from(folder: &Path, url: &str) -> io::Result<()> {
    let origin = folder.join("../origin");
    fs_err::tokio::create_dir_all(&origin).await?;
    committed(&origin).await?;
    let first = git(&origin, &["rev-parse", "HEAD"]).await?;
    wrote(&origin, "root.txt", b"second\n").await?;
    git(&origin, &["commit", "-q", "-am", "second"]).await?;
    git(folder, &["-c", "protocol.file.allow=always", "submodule", "add", "-q", "../origin", "apps/sub"]).await?;
    git(folder, &["config", "-f", ".gitmodules", "submodule.apps/sub.url", url]).await?;
    git(&folder.join("apps/sub"), &["checkout", "-q", &first]).await?;
    git(folder, &["commit", "-q", "-am", "submodule"]).await?;
    git(&folder.join("apps/sub"), &["checkout", "-q", "main"]).await.map(drop)
}

/// A submodule of a remote a builder reaches, moved on disk.
async fn submodule_moved(folder: &Path) -> io::Result<()> { submodule_from(folder, "https://example.invalid/origin.git").await }

/// A moved submodule whose move `git add` stages.
async fn submodule_staged(folder: &Path) -> io::Result<()> {
    submodule_moved(folder).await?;
    git(folder, &["add", "apps/sub"]).await.map(drop)
}

/// A moved submodule under `diff.ignoreSubmodules=all`, which `git status` reads and `git add` does not.
async fn submodule_moved_under_diff_ignore(folder: &Path) -> io::Result<()> {
    submodule_moved(folder).await?;
    git(folder, &["config", "diff.ignoreSubmodules", "all"]).await.map(drop)
}

/// A moved submodule whose `.gitmodules` entry gains `ignore = all` on disk, which `git add` reads and keeps the committed gitlink by.
async fn submodule_ignored_in_gitmodules(folder: &Path) -> io::Result<()> {
    submodule_moved(folder).await?;
    git(folder, &["config", "-f", ".gitmodules", "submodule.apps/sub.ignore", "all"]).await.map(drop)
}

/// A moved submodule with a tracked file of its own changed.
async fn submodule_dirty(folder: &Path) -> io::Result<()> {
    submodule_moved(folder).await?;
    wrote(folder, "apps/sub/root.txt", b"uncommitted\n").await
}

/// A moved submodule holding a file its repository does not track.
async fn submodule_untracked(folder: &Path) -> io::Result<()> {
    submodule_moved(folder).await?;
    wrote(folder, "apps/sub/new.txt", b"untracked\n").await
}

/// `path` changed on two branches and merged, its conflict on disk and unresolved in the index.
async fn conflicted(folder: &Path, path: &str) -> io::Result<()> {
    git(folder, &["checkout", "-q", "-b", "other"]).await?;
    wrote(folder, path, b"other\n").await?;
    git(folder, &["commit", "-q", "-am", "other"]).await?;
    git(folder, &["checkout", "-q", "main"]).await?;
    wrote(folder, path, b"main\n").await?;
    git(folder, &["commit", "-q", "-am", "main"]).await?;
    // Git ends a merge that leaves a conflict with status 1.
    let merged = Command::new("git").arg("-C").arg(folder).args(["merge", "-q", "other"]).stdin(Stdio::null()).stdout(Stdio::null()).status().await?;
    (merged.code() == Some(1)).ok_or_else(|| io::Error::other(format!("the merge of `{path}` ended with {merged}, where a conflict ends it with 1")))
}

/// A file under large-file storage staged at the repository's root, outside `apps`, cleaned into its pointer by `git-lfs`.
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
async fn a_snapshot_is_the_tree_git_writes_from_a_copy_of_the_index(#[case] changed: impl AsyncFn(&Path) -> io::Result<()>, #[case] pathspecs: &[&str]) -> Result<(), Failure> {
    let home = TempDir::new()?;
    let folder = home.path().join("repository");
    fs_err::tokio::create_dir_all(&folder).await?;
    committed(&folder).await?;
    changed(&folder).await?;
    let (before, want) = (index(&folder).await?, oracle(&folder, pathspecs).await?);
    let head = git(&folder, &["rev-parse", "HEAD"]).await?;
    let taken = snapshot(folder.clone(), pathspecs.iter().map(|&pathspec| pathspec.to_owned()).collect()).await?;
    assert_eq!(taken.tree.to_string(), want, "decision 354: the tree of `git add -A -- {pathspecs:?}` from a copied index");
    assert_eq!(index(&folder).await?, before, "DESIGN 09.1: the user's index is untouched");
    assert_ne!(want, git(&folder, &["rev-parse", "HEAD:"]).await?, "the case changed what a build reads");
    let named = git(&folder, &["rev-parse", &format!("{SNAPSHOTS}{want}")]).await?;
    let parent = git(&folder, &["rev-parse", &format!("{named}^")]).await?;
    let tree = git(&folder, &["rev-parse", &format!("{named}^{{tree}}")]).await?;
    let author = git(&folder, &["log", "-1", "--format=%an <%ae>", &named]).await?;
    assert_eq!(
        (named, parent, tree, author),
        (taken.commit.to_string(), head, want, "Trial <trial@example.com>".to_owned()),
        "decision 358: the ref names a commit of the tree whose parent is HEAD and whose author is this computer's"
    );
    Ok(())
}

#[tokio::test]
async fn a_second_snapshot_of_one_tree_names_the_first_commit() -> Result<(), Failure> {
    let home = TempDir::new()?;
    committed(home.path()).await?;
    staged_and_on_disk(home.path()).await?;
    let first = snapshot(home.path().to_owned(), vec!["apps".to_owned()]).await?;
    // A commit's time has whole seconds, so a new commit of one tree a second later takes another id.
    tokio::time::sleep(Duration::from_millis(1100)).await;
    let second = snapshot(home.path().to_owned(), vec!["apps".to_owned()]).await?;
    assert_eq!((second.tree, second.commit), (first.tree, first.commit), "BuildKit keys a Git source by its commit, so one tree keeps one commit while HEAD stays");
    Ok(())
}

#[tokio::test]
async fn a_snapshot_states_head_and_each_path_it_takes_from_the_index_or_the_disk_with_its_size() -> Result<(), Failure> {
    let home = TempDir::new()?;
    committed(home.path()).await?;
    staged_and_on_disk(home.path()).await?;
    let taken = snapshot(home.path().to_owned(), vec!["apps".to_owned()]).await?;
    let entered = taken.entered.iter().map(|(path, &entered)| (path.to_string(), entered)).collect::<Vec<_>>();
    assert_eq!(
        (taken.revision.map(|revision| revision.to_string()), taken.epoch.to_string(), entered),
        (
            Some(git(home.path(), &["rev-parse", "HEAD"]).await?),
            git(home.path(), &["log", "-1", "--format=%ct", "HEAD"]).await?,
            [("apps/web/index.js", 31), ("apps/web/new.js", 10), ("apps/web/package.json", 30), ("root.txt", 15)].map(|(path, size)| (path.to_owned(), Entered::Blob { size })).to_vec()
        ),
        "DESIGN 09.1: a build's epoch is HEAD's committer time, and `plan` states HEAD and each file a build reads from the index or the disk with its size, the disk's over the index's, and \
         no ignored file or change of the disk outside the paths"
    );
    Ok(())
}

#[rstest]
#[case::staged(submodule_staged)]
#[case::on_disk(submodule_moved)]
#[tokio::test]
async fn a_snapshot_states_a_moved_submodule_by_the_commit_it_takes(#[case] moved: impl AsyncFn(&Path) -> io::Result<()>) -> Result<(), Failure> {
    let home = TempDir::new()?;
    let folder = home.path().join("repository");
    fs_err::tokio::create_dir_all(&folder).await?;
    committed(&folder).await?;
    moved(&folder).await?;
    let taken = snapshot(folder.clone(), vec!["apps".to_owned()]).await?;
    let checked_out = git(&folder.join("apps/sub"), &["rev-parse", "HEAD"]).await?;
    assert_eq!(
        taken.entered.iter().map(|(path, entered)| (path.to_string(), *entered)).collect::<Vec<_>>(),
        [("apps/sub".to_owned(), Entered::Commit { id: checked_out.parse()? })],
        "DESIGN 09.1: `plan` states a submodule a build takes at another commit by that commit, whose object the superproject does not hold"
    );
    Ok(())
}

// BuildKit's Git source runs `git submodule update --init --recursive` over its whole checkout unless its URL states `submodules=false`
// (`buildkit@v0.35.1 source/git/source.go:1292`), so a build fetches submodules only where its paths hold one.
#[rstest]
#[case::inside(&["apps"], "https://example.invalid/origin.git", true)]
#[case::outside_of_no_reachable_remote(&["libs"], "../origin", false)]
#[tokio::test]
async fn a_snapshot_states_whether_its_paths_hold_a_submodule(#[case] pathspecs: &[&str], #[case] url: &str, #[case] held: bool) -> Result<(), Failure> {
    let home = TempDir::new()?;
    let folder = home.path().join("repository");
    fs_err::tokio::create_dir_all(&folder).await?;
    committed(&folder).await?;
    submodule_from(&folder, url).await?;
    let taken = snapshot(folder.clone(), pathspecs.iter().map(|&pathspec| pathspec.to_owned()).collect()).await;
    assert_matches!(taken, Ok(taken) if taken.submodules == held, "a submodule at `apps/sub` of `{url}` lies inside {pathspecs:?}: {held}, and one outside them is refused by no snapshot");
    Ok(())
}

#[tokio::test]
async fn a_clean_tree_names_head() -> Result<(), Failure> {
    let home = TempDir::new()?;
    committed(home.path()).await?;
    wrote(home.path(), "notes/outside.txt", b"outside every path\n").await?;
    let taken = snapshot(home.path().to_owned(), vec!["apps".to_owned()]).await?;
    let (head, tree) = (git(home.path(), &["rev-parse", "HEAD"]).await?, git(home.path(), &["rev-parse", "HEAD:"]).await?);
    let named = git(home.path(), &["rev-parse", &format!("{SNAPSHOTS}{tree}")]).await?;
    assert_eq!((taken.tree.to_string(), taken.commit.to_string(), named), (tree, head.clone(), head), "DESIGN 09.1: a clean tree's ref points at HEAD, and a file outside every path is never read");
    Ok(())
}

#[tokio::test]
async fn a_laptop_s_uncommitted_work_and_a_shallow_clone_of_it_committed_give_one_tree() -> Result<(), Failure> {
    let home = TempDir::new()?;
    let (laptop, pushed, ci) = (home.path().join("laptop"), home.path().join("pushed"), home.path().join("ci"));
    fs_err::tokio::create_dir_all(&laptop).await?;
    committed(&laptop).await?;
    wrote(&laptop, "libs/x/lib.js", b"export const x = 1\n// one\n").await?;
    git(&laptop, &["commit", "-q", "-am", "second"]).await?;
    git(home.path(), &["clone", "-q", "--bare", "laptop", "origin.git"]).await?;
    staged_and_on_disk(&laptop).await?;
    let work = snapshot(laptop.clone(), Vec::new()).await?;
    git(home.path(), &["clone", "-q", "origin.git", "pushed"]).await?;
    for path in ["apps/web/index.js", "apps/web/new.js", "apps/web/package.json", "root.txt", "libs/x/lib.js"] {
        fs_err::tokio::copy(laptop.join(path), pushed.join(path)).await?;
    }
    git(&pushed, &["-c", "user.name=CI", "-c", "user.email=ci@example.com", "add", "-A"]).await?;
    git(&pushed, &["-c", "user.name=CI", "-c", "user.email=ci@example.com", "commit", "-q", "-m", "work"]).await?;
    git(&pushed, &["push", "-q", "origin", "main"]).await?;
    // A local clone takes no depth, and `--no-local` sends it through Git's transport, which does.
    git(home.path(), &["clone", "-q", "--no-local", "--depth", "1", "origin.git", "ci"]).await?;
    let clean = snapshot(ci.clone(), Vec::new()).await?;
    assert_eq!(git(&ci, &["rev-parse", "--is-shallow-repository"]).await?, "true", "the CI clone is shallow");
    assert_eq!(work.tree, clean.tree, "trial 27: uncommitted work on a laptop and that work committed in a shallow clone give one tree id");
    assert_eq!(clean.commit.to_string(), git(&ci, &["rev-parse", "HEAD"]).await?, "a clean clone's snapshot is its HEAD");
    Ok(())
}

#[tokio::test]
async fn a_snapshot_limited_by_pathspecs_gives_each_app_s_paths_the_subtrees_a_full_one_gives() -> Result<(), Failure> {
    // Files of a tree large enough that a walk of all of it shows in its time.
    const FILES: usize = 20_000;
    const PATHS: [&str; 3] = ["apps/web", "libs/x", "root.txt"];
    let home = TempDir::new()?;
    committed(home.path()).await?;
    for file in 0..FILES {
        wrote(home.path(), &format!("vendor/{}/{file}.txt", file % 100), file.to_string().as_bytes()).await?;
    }
    git(home.path(), &["add", "-A"]).await?;
    git(home.path(), &["commit", "-q", "-m", "vendor"]).await?;
    staged_and_on_disk(home.path()).await?;
    wrote(home.path(), "notes/large.txt", &vec![b'n'; 1 << 20]).await?;
    let started = Instant::now();
    let limited = snapshot(home.path().to_owned(), PATHS.map(str::to_owned).to_vec()).await?;
    let (limited_time, started) = (started.elapsed(), Instant::now());
    let full = snapshot(home.path().to_owned(), Vec::new()).await?;
    let took = format!("trial 31 over {FILES} files: limited to {} in {:.3} s, whole in {:.3} s\n", PATHS.join(", "), limited_time.as_secs_f64(), started.elapsed().as_secs_f64());
    tokio::io::stdout().write_all(took.as_bytes()).await?;
    for path in PATHS {
        let (one, other) = (git(home.path(), &["rev-parse", &format!("{}:{path}", limited.tree)]).await?, git(home.path(), &["rev-parse", &format!("{}:{path}", full.tree)]).await?);
        assert_eq!(one, other, "trial 31: `{path}` holds one id in the limited and the whole snapshot");
    }
    let outside = git(home.path(), &["ls-tree", "--name-only", &limited.tree.to_string(), "notes"]).await?;
    assert_eq!(
        (outside.as_str(), git(home.path(), &["ls-tree", "--name-only", &full.tree.to_string(), "notes"]).await?.as_str()),
        ("", "notes"),
        "DESIGN 09.1: a file outside every app's paths enters the whole snapshot alone"
    );
    Ok(())
}

/// A file under large-file storage inside `apps`, untracked.
async fn large_file_inside(folder: &Path) -> io::Result<()> {
    wrote(folder, ".gitattributes", b"*.bin filter=lfs diff=lfs merge=lfs -text\n").await?;
    wrote(folder, "apps/web/model.bin", b"version https://git-lfs.github.com/spec/v1\n").await
}

/// That file committed.
async fn large_file_committed(folder: &Path) -> io::Result<()> {
    large_file_inside(folder).await?;
    git(folder, &["add", "-A"]).await?;
    git(folder, &["commit", "-q", "-m", "model"]).await.map(drop)
}

// BuildKit's Git source checks out a pointer file, and runs `git submodule update --init --recursive` against each submodule's own remote
// with no session, so no credential, an SSH agent, or this computer's folders (`research/build-input.md` section 13); `git write-tree` refuses
// an index holding an unmerged path, which `git add -A -- apps` leaves unmerged outside `apps`.
#[rstest]
#[case::large_file_untracked(large_file_inside, "apps/web/model.bin", Unbuilt::Stored)]
#[case::large_file_tracked(large_file_committed, "apps/web/model.bin", Unbuilt::Stored)]
#[case::submodule_dirty(submodule_dirty, "apps/sub", Unbuilt::Unclean)]
#[case::submodule_untracked(submodule_untracked, "apps/sub", Unbuilt::Unclean)]
#[case::submodule_dirty_under_diff_ignore(
    async |folder: &Path| {
        submodule_dirty(folder).await?;
        git(folder, &["config", "diff.ignoreSubmodules", "all"]).await.map(drop)
    },
    "apps/sub",
    Unbuilt::Unclean
)]
#[case::submodule_dirty_ignored_by_its_own_setting(
    async |folder: &Path| {
        submodule_dirty(folder).await?;
        git(folder, &["config", "submodule.apps/sub.ignore", "dirty"]).await.map(drop)
    },
    "apps/sub",
    Unbuilt::Unclean
)]
#[case::submodule_relative(async |folder: &Path| submodule_from(folder, "../origin").await, "apps/sub", Unbuilt::Unreached)]
#[case::submodule_over_ssh(async |folder: &Path| submodule_from(folder, "git@example.invalid:origin.git").await, "apps/sub", Unbuilt::Unreached)]
#[case::unmerged_outside(async |folder: &Path| conflicted(folder, "libs/x/lib.js").await, "libs/x/lib.js", Unbuilt::Unmerged)]
#[tokio::test]
async fn a_path_no_builder_can_take_is_refused_by_name(#[case] changed: impl AsyncFn(&Path) -> io::Result<()>, #[case] named: &str, #[case] reason: Unbuilt) -> Result<(), Failure> {
    let home = TempDir::new()?;
    let folder = home.path().join("repository");
    fs_err::tokio::create_dir_all(&folder).await?;
    committed(&folder).await?;
    changed(&folder).await?;
    let refused = snapshot(folder.clone(), vec!["apps".to_owned()]).await;
    assert_matches!(refused, Err(Unsnapped::Refused { path, reason: refusal }) if path == named && refusal == reason, "DESIGN 09.1: `{named}` is refused as {reason:?}");
    Ok(())
}

#[tokio::test]
async fn git_daemon_serves_the_snapshot_s_ref_on_loopback_while_held() -> Result<(), Failure> {
    let home = TempDir::new()?;
    let folder = home.path().join("repository");
    fs_err::tokio::create_dir_all(&folder).await?;
    committed(&folder).await?;
    staged_and_on_disk(&folder).await?;
    let taken = snapshot(folder.clone(), vec!["apps".to_owned()]).await?;
    let builder = home.path().join("builder");
    fs_err::tokio::create_dir_all(&builder).await?;
    git(&builder, &["init", "-q", "--bare"]).await?;
    let held = served(&taken.repository).await?;
    let reference = format!("{SNAPSHOTS}{}", taken.tree);
    // BuildKit's Git source fetches a named ref into a tag of that name at depth 1 (`research/build-input.md` section 13).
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
async fn one_repository_keeps_one_port_across_commands_and_two_at_once_share_it() -> Result<(), Failure> {
    let home = TempDir::new()?;
    committed(home.path()).await?;
    let taken = snapshot(home.path().to_owned(), Vec::new()).await?;
    let first = served(&taken.repository).await?.port;
    tokio::time::sleep(Duration::from_millis(100)).await;
    let (again, beside) = (served(&taken.repository).await?, served(&taken.repository).await?);
    let url = format!("git://127.0.0.1:{}/{}", beside.port, beside.path);
    let listed = git(home.path(), &["ls-remote", &url, &format!("{SNAPSHOTS}{}", taken.tree)]).await?;
    assert_eq!(
        (again.port, beside.port, listed),
        (first, first, format!("{}\t{SNAPSHOTS}{}", taken.commit, taken.tree)),
        "decision 578: a later command serves the repository on its first port, and a second command at once serves it there beside it"
    );
    Ok(())
}
