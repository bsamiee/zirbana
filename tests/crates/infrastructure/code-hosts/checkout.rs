use core::{assert_matches, iter};
use std::collections::{BTreeMap, BTreeSet};
use std::path::{Path, PathBuf};
use std::{env, ffi::OsString, fs::Permissions, os::unix::fs::PermissionsExt};

use gix::bstr::ByteSlice;
use rstest::rstest;
use tempfile::TempDir;
use walkdir::WalkDir;
use zirbana_accounts_tests::{Loss, Outcome, swept};
use zirbana_code_hosts::GitHubError;
use zirbana_code_hosts_tests::{LOGIN, TOKEN, committed, git};
use zirbana_faults::Fault;

use crate::{SUBMODULE_HOST, open, with_repository};

// --- [FIXTURES] ------------------------------------------------------------------------

fn write_file(folder: &Path, path: &str, text: &str) -> Outcome<PathBuf> {
    let file = folder.join(path);
    fs_err::create_dir_all(file.parent().ok_or("missing parent directory")?)?;
    fs_err::write(&file, text)?;
    fs_err::set_permissions(&file, Permissions::from_mode(0o700))?;
    Ok(file)
}

fn home_file(home: &Path, path: &str, text: &str) -> Outcome<Vec<(&'static str, OsString)>> {
    write_file(home, path, text)?;
    Ok(vec![("HOME", home.into())])
}

fn files(root: &Path) -> Outcome<BTreeMap<PathBuf, Vec<u8>>> {
    let paths = WalkDir::new(root).into_iter().filter_map(|entry| entry.map(|entry| entry.file_type().is_file().then(|| entry.into_path())).transpose());
    paths
        .map(|path| {
            let path = path?;
            Ok((path.strip_prefix(root)?.to_owned(), fs_err::read(path)?))
        })
        .collect()
}

// --- [TESTS] ---------------------------------------------------------------------------

#[rstest]
#[case::defaults(|_: &Path| Ok(Vec::new()))]
#[case::autocrlf(|home: &Path| home_file(home, ".gitconfig", "[core]\n\tautocrlf = true\n"))]
#[case::attributes(|home: &Path| home_file(home, ".config/git/attributes", "word text eol=crlf\n"))]
#[case::post_checkout_hook(|home: &Path| {
    write_file(home, "hooks/post-checkout", "#!/bin/sh\necho hooked > word\n")?;
    Ok(vec![("GIT_TEMPLATE_DIR", home.into())])
})]
#[case::other_repository(|home: &Path| {
    let shallow = write_file(home, "shallow", "0000000000000000000000000000000000000001\n")?;
    Ok(vec![("GIT_DIR", home.join("other.git").into()), ("GIT_INDEX_FILE", home.join("index").into()), ("GIT_SHALLOW_FILE", shallow.into())])
})]
fn the_commit_and_submodules_ignore_caller_settings(#[case] environment: fn(&Path) -> Outcome<Vec<(&'static str, OsString)>>) -> Outcome {
    let home = TempDir::new()?;
    with_repository(environment(home.path())?, async |repo| {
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
fn a_commit_from_another_repository_fails_before_fetch() -> Outcome {
    with_repository([], async |repo| {
        let lib = open("lib").await?;
        let source = lib.commit(&git(&repo.hosts.repository("acme/lib"), &["rev-parse", "HEAD"])?)?;
        let result = repo.checkout(source, None).await;
        assert_matches!(result, Err(GitHubError::WrongOrigin { source_id, available }) if (source_id, available) == (lib.id(), repo.github.id()), "commit {source:?}");
        assert_eq!(repo.hosts.state().logins, [].into(), "Git requests");
        Ok(())
    })
}

#[rstest]
#[case::netrc(|home: &Path| home_file(home, ".netrc", &format!("machine github.com login x-access-token password {TOKEN}\n")))]
#[case::extra_header(|_: &Path| Ok(vec![("GIT_CONFIG_COUNT", "1".into()), ("GIT_CONFIG_KEY_0", "http.extraHeader".into()), ("GIT_CONFIG_VALUE_0", format!("Authorization: {LOGIN}").into())]))]
#[case::askpass(|home: &Path| {
    let prompt = write_file(home, "ask", &format!("#!/bin/sh\ncase $1 in U*) echo x-access-token;; *) echo {TOKEN};; esac\n"))?;
    Ok(vec![("GIT_ASKPASS", prompt.clone().into()), ("SSH_ASKPASS", prompt.into())])
})]
fn private_repositories_ignore_caller_credentials(#[case] environment: fn(&Path) -> Outcome<Vec<(&'static str, OsString)>>) -> Outcome {
    let home = TempDir::new()?;
    with_repository(environment(home.path())?, async |repo| {
        assert_matches!(repo.checkout(repo.commit("HEAD")?, None).await, Err(GitHubError::Clone { .. }), "private repository without a credential");
        assert_eq!((&repo.hosts.state().logins, fs_err::read_dir(repo.scratch)?.count()), (&[("github.com".to_owned(), None)].into(), 0), "logins and remaining directories");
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
        let result = repo.checkout(repo.github.commit(&redirected)?, Some(TOKEN)).await;
        assert_matches!(result, Err(GitHubError::Clone { .. }), "submodule redirect to {SUBMODULE_HOST}");
        assert_eq!(repo.hosts.state().logins, [("github.com".to_owned(), Some(LOGIN.to_owned())), (SUBMODULE_HOST.to_owned(), None)].into(), "logins by host");
        let arguments = fs_err::read(&log)?;
        let leaks = files(checkout.path())?.into_iter().chain([(log, arguments)]).filter(|(_, bytes)| contains_token(bytes)).map(|(file, _)| file).collect::<BTreeSet<_>>();
        assert_eq!(leaks, BTreeSet::new(), "files or Git arguments containing the token");
        let missing = repo.github.commit("00000000000000000000000000000000000000ff")?;
        let error = repo.checkout(missing, Some(TOKEN)).await.err().ok_or("checkout succeeded for a missing commit")?;
        assert_matches!(&error, GitHubError::Clone { commit, .. } if *commit == missing.id, "missing commit {missing:?}");
        assert!(!contains_token(format!("{error} {error:?}").as_bytes()), "checkout error contains the token");
        Ok(())
    })
}

#[test]
fn cancellation_at_any_request_removes_the_checkout() -> Outcome {
    with_repository([], async |repo| {
        let source = repo.commit("HEAD~1")?;
        swept(Fault::KilledBefore, async |line| {
            let checkout = repo.internet.losing(line, Loss::Closed, line.until_killed(Box::pin(repo.checkout(source, Some(TOKEN))))).await;
            drop(checkout.transpose()?);
            assert_eq!(fs_err::read_dir(repo.scratch)?.count(), 0, "directories left after cancellation");
            Ok(())
        })
        .await
    })
}
