use core::{assert_matches, iter};
use std::collections::{BTreeMap, BTreeSet};
use std::path::{Path, PathBuf};
use std::{env, fs::Permissions, os::unix::fs::PermissionsExt};

use gix::bstr::ByteSlice;
use itertools::Itertools;
use tempfile::TempDir;
use walkdir::WalkDir;
use zirbana_accounts_tests::{Loss, Outcome};
use zirbana_code_hosts::github::GitHubError;
use zirbana_code_hosts::{CheckoutError, Commit};
use zirbana_code_hosts_tests::{LOGIN, TOKEN, committed, git};
use zirbana_faults::Fault;

use crate::{SUBMODULE_HOST, with_repository};

// --- [OPERATIONS] ----------------------------------------------------------------------

fn files(root: &Path) -> Outcome<BTreeMap<PathBuf, Vec<u8>>> {
    let files = WalkDir::new(root).into_iter().filter_ok(|entry| entry.file_type().is_file());
    let contents = files.map(|entry| {
        let path = entry?.into_path();
        Ok((path.strip_prefix(root)?.to_owned(), fs_err::read(path)?))
    });
    contents.collect()
}

// --- [FIXTURES] ------------------------------------------------------------------------

fn write_file(folder: &Path, path: &str, text: &str) -> Outcome<PathBuf> {
    let file = folder.join(path);
    fs_err::create_dir_all(file.parent().ok_or("missing parent directory")?)?;
    fs_err::write(&file, text)?;
    fs_err::set_permissions(&file, Permissions::from_mode(0o700))?;
    Ok(file)
}

// --- [TESTS] ---------------------------------------------------------------------------

#[test]
fn the_commit_and_submodules_ignore_caller_settings() -> Outcome {
    let home = TempDir::new()?;
    write_file(home.path(), ".gitconfig", "[core]\n\tautocrlf = true\n")?;
    write_file(home.path(), "git/attributes", "word text eol=crlf\n")?;
    write_file(home.path(), "hooks/post-checkout", "#!/bin/sh\necho hooked > word\n")?;
    let shallow = write_file(home.path(), "shallow", "0000000000000000000000000000000000000001\n")?;
    let own = ["HOME", "XDG_CONFIG_HOME", "GIT_TEMPLATE_DIR"].map(|name| (name, home.path().into()));
    let elsewhere = [("GIT_DIR", home.path().join("other.git").into()), ("GIT_INDEX_FILE", home.path().join("index").into()), ("GIT_SHALLOW_FILE", shallow.into())];
    with_repository(iter::chain(own, elsewhere), async |repo| {
        let source = repo.commit("HEAD~1")?;
        let checkout = repo.checkout(source, Some(TOKEN)).await?;
        let words = files(checkout.path())?.into_iter().filter(|(path, _)| path.ends_with("word")).collect::<BTreeMap<_, _>>();
        let expected = [("word", "first\n"), ("base/word", "base\n"), ("lib/word", "lib\n"), ("lib/base/word", "base\n"), ("far/word", "far\n")];
        assert_eq!(words, expected.map(|(path, text)| (path.into(), text.as_bytes().to_vec())).into(), "files of {source:?}");
        let head = git(checkout.path(), &["rev-parse", "HEAD"])?;
        assert_eq!((head, git(checkout.path(), &["status", "--porcelain"])?), (source.id.to_string(), String::new()), "HEAD and working tree status");
        checkout.close()?;
        assert_eq!(fs_err::read_dir(repo.scratch)?.count(), 0, "directories left after checkout");
        Ok(())
    })
}

#[test]
fn private_repositories_ignore_caller_credentials() -> Outcome {
    let home = TempDir::new()?;
    write_file(home.path(), ".netrc", &format!("machine github.com login x-access-token password {TOKEN}\n"))?;
    let prompt = write_file(home.path(), "ask", &format!("#!/bin/sh\ncase $1 in U*) echo x-access-token;; *) echo {TOKEN};; esac\n"))?;
    let header = [("GIT_CONFIG_COUNT", "1".into()), ("GIT_CONFIG_KEY_0", "http.extraHeader".into()), ("GIT_CONFIG_VALUE_0", format!("Authorization: {LOGIN}").into())];
    let environment = [("HOME", home.path().into()), ("GIT_ASKPASS", prompt.clone().into()), ("SSH_ASKPASS", prompt.into())];
    with_repository(iter::chain(header, environment), async |repo| {
        assert_matches!(repo.checkout(repo.commit("HEAD")?, None).await, Err(GitHubError::Checkout(CheckoutError::Git { .. })), "private repository without a credential");
        assert_eq!((repo.hosts.logins(), fs_err::read_dir(repo.scratch)?.count()), ([("github.com".to_owned(), None)].into(), 0), "logins and remaining directories");
        Ok(())
    })
}

#[test]
fn only_the_origin_receives_the_token() -> Outcome {
    let tools = TempDir::new()?;
    let log = tools.path().join("arguments");
    write_file(tools.path(), "git", &format!("#!/bin/sh\necho \"$@\" >> '{}'\nPATH=${{PATH#*:}} exec git \"$@\"\n", log.display()))?;
    let path = env::var_os("PATH").ok_or("missing PATH")?;
    let path = env::join_paths(iter::once(tools.path().to_owned()).chain(env::split_paths(&path)))?;
    with_repository([("PATH", path), ("GIT_TRACE_CURL", "1".into()), ("GIT_TRACE_REDACT", "0".into())], async |repo| {
        let contains_token = |bytes: &[u8]| bytes.contains_str(TOKEN) || bytes.contains_str(LOGIN.trim_start_matches("Basic "));
        let checkout = repo.checkout(repo.commit("HEAD~1")?, Some(TOKEN)).await?;
        let far = git(&checkout.path().join("far"), &["rev-parse", "HEAD"])?;
        let redirected = committed(&repo.hosts.repository("acme/shop"), &[], &[("moved", "../moved.git", &far)])?;
        let result = repo.checkout(Commit { repository: repo.github.id(), id: redirected.parse()? }, Some(TOKEN)).await;
        assert_matches!(result, Err(GitHubError::Checkout(CheckoutError::Git { .. })), "submodule redirect to {SUBMODULE_HOST}");
        assert_eq!(repo.hosts.logins(), [("github.com".to_owned(), Some(LOGIN.to_owned())), (SUBMODULE_HOST.to_owned(), None)].into(), "logins by host");
        let arguments = fs_err::read(&log)?;
        let leaks = files(checkout.path())?.into_iter().chain([(log, arguments)]).filter(|(_, bytes)| contains_token(bytes)).map(|(file, _)| file).collect::<BTreeSet<_>>();
        assert_eq!(leaks, BTreeSet::new(), "files or Git arguments containing the token");
        let missing = Commit { repository: repo.github.id(), id: "00000000000000000000000000000000000000ff".parse()? };
        let error = repo.checkout(missing, Some(TOKEN)).await.err().ok_or("checkout succeeded for a missing commit")?;
        assert_matches!(&error, GitHubError::Checkout(CheckoutError::Git { commit, .. }) if *commit == missing.id, "missing commit {missing:?}");
        assert!(!contains_token(format!("{error} {error:?}").as_bytes()), "checkout error contains the token");
        Ok(())
    })
}

#[test]
fn a_checkout_cancelled_while_it_fetches_a_submodule_leaves_no_folder() -> Outcome {
    with_repository([], async |repo| {
        let point = Fault::CrashBefore.at(4);
        let checkout = repo.internet.losing(&point, Loss::Closed, point.run(Box::pin(repo.checkout(repo.commit("HEAD~1")?, Some(TOKEN))))).await;
        assert_matches!(checkout, None, "the fifth request cancels the checkout");
        assert_eq!(fs_err::read_dir(repo.scratch)?.count(), 0, "directories left after cancellation");
        Ok(())
    })
}
