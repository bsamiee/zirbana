use core::{assert_matches, iter};
use std::collections::{BTreeMap, BTreeSet};
use std::env;
use std::ffi::OsString;
use std::fs::Permissions;
use std::os::unix::fs::PermissionsExt;
use std::path::{Path, PathBuf};

use rstest::rstest;
use tempfile::TempDir;
use zirbana_accounts_tests::{Loss, Outcome, swept};
use zirbana_code_hosts::GitHubError;
use zirbana_code_hosts_tests::{LOGIN, TOKEN, committed, git};
use zirbana_faults::Fault;

use crate::hosting::{ELSEWHERE, files, hosted};

// --- [TYPES] ---------------------------------------------------------------------------

type Variables = Vec<(&'static str, OsString)>;

// --- [FIXTURES] ------------------------------------------------------------------------

fn wrote(folder: &Path, path: &str, text: &str) -> Outcome<PathBuf> {
    let file = folder.join(path);
    fs_err::create_dir_all(file.parent().ok_or("a file has a folder")?)?;
    fs_err::write(&file, text)?;
    fs_err::set_permissions(&file, Permissions::from_mode(0o700))?;
    Ok(file)
}

fn at_home(home: &Path, path: &str, text: &str) -> Outcome<Variables> {
    wrote(home, path, text)?;
    Ok(vec![("HOME", home.into())])
}

// --- [TESTS] ---------------------------------------------------------------------------

#[rstest]
#[case::nothing(|_: &Path| Ok(Vec::new()))]
#[case::settings(|home: &Path| at_home(home, ".gitconfig", "[core]\n\tautocrlf = true\n"))]
#[case::attributes(|home: &Path| at_home(home, ".config/git/attributes", "word text eol=crlf\n"))]
#[case::hooks(|home: &Path| {
    wrote(home, "hooks/post-checkout", "#!/bin/sh\necho hooked > word\n")?;
    Ok(vec![("GIT_TEMPLATE_DIR", home.into())])
})]
#[case::a_hook_of_another_repository(|home: &Path| {
    let shallow = wrote(home, "shallow", "0000000000000000000000000000000000000001\n")?;
    Ok(vec![("GIT_DIR", home.join("other.git").into()), ("GIT_INDEX_FILE", home.join("index").into()), ("GIT_SHALLOW_FILE", shallow.into())])
})]
fn a_checkout_is_the_commit_and_its_submodules_whatever_the_caller_set(#[case] caller: fn(&Path) -> Outcome<Variables>) -> Outcome {
    let home = TempDir::new()?;
    hosted(caller(home.path())?, async |hosted| {
        let source = hosted.commit("HEAD~1")?;
        let checkout = hosted.checkout(source, Some(TOKEN)).await?;
        let held = files(checkout.path())?.into_iter().filter(|(path, _)| path.ends_with("word")).map(|(path, text)| Ok((path, String::from_utf8(text)?))).collect::<Outcome<BTreeMap<_, _>>>()?;
        let want = [("word", "first\n"), ("base/word", "base\n"), ("lib/word", "lib\n"), ("lib/base/word", "base\n"), ("far/word", "far\n")];
        assert_eq!(held, want.map(|(path, text)| (path.into(), text.to_owned())).into(), "files of {source:?}");
        assert_eq!(
            (git(checkout.path(), &["rev-parse", "HEAD"])?, git(checkout.path(), &["status", "--porcelain"])?),
            (source.id.to_string(), String::new()),
            "the commit checked out and what differs from it"
        );
        checkout.close()?;
        assert_eq!(fs_err::read_dir(hosted.scratch)?.count(), 0, "folders left after the checkout");
        Ok(())
    })
}

#[test]
fn a_token_reaches_its_own_origin_and_nothing_else() -> Outcome {
    let tools = TempDir::new()?;
    let ran = tools.path().join("ran");
    wrote(tools.path(), "git", &format!("#!/bin/sh\necho \"$@\" >> '{}'\nPATH=${{PATH#*:}} exec git \"$@\"\n", ran.display()))?;
    let found = env::var_os("PATH").ok_or("no PATH")?;
    hosted([("PATH", env::join_paths(iter::once(tools.path().to_owned()).chain(env::split_paths(&found)))?), ("GIT_TRACE_CURL", "1".into()), ("GIT_TRACE_REDACT", "0".into())], async |hosted| {
        let secret = LOGIN.trim_start_matches("Basic ");
        let is_told = |text: &[u8]| [TOKEN, secret].into_iter().any(|secret| text.windows(secret.len()).any(|held| held == secret.as_bytes()));
        let checkout = hosted.checkout(hosted.commit("HEAD~1")?, Some(TOKEN)).await?;
        let far = git(&checkout.path().join("far"), &["rev-parse", "HEAD"])?;
        let redirected = committed(&hosted.hosts.repository("acme/shop"), &[], &[("moved", "../moved.git", &far)])?;
        let followed = hosted.checkout(hosted.github.commit(&redirected)?, Some(TOKEN)).await;
        assert_matches!(followed, Err(GitHubError::Clone { .. }), "a submodule the code host sends to {ELSEWHERE}");
        assert_eq!(hosted.hosts.state().logins, [("github.com".to_owned(), Some(LOGIN.to_owned())), (ELSEWHERE.to_owned(), None)].into(), "each host with the logins it was sent");
        let told = files(checkout.path())?.into_iter().chain([(ran.clone(), fs_err::read(&ran)?)]).filter(|(_, text)| is_told(text)).map(|(path, _)| path).collect::<BTreeSet<_>>();
        assert_eq!(told, BTreeSet::new(), "files and argument lists that hold the token");
        let gone = hosted.github.commit("00000000000000000000000000000000000000ff")?;
        let refused = hosted.checkout(gone, Some(TOKEN)).await.err().ok_or("a commit nobody has was checked out")?;
        assert_matches!(&refused, GitHubError::Clone { commit, .. } if *commit == gone.id);
        assert!(!is_told(format!("{refused} {refused:?}").as_bytes()), "the error of a missing commit holds the token");
        Ok(())
    })
}

#[rstest]
#[case::a_login_file(|home: &Path| at_home(home, ".netrc", &format!("machine github.com login x-access-token password {TOKEN}\n")))]
#[case::a_header(|_: &Path| Ok(vec![("GIT_CONFIG_COUNT", "1".into()), ("GIT_CONFIG_KEY_0", "http.extraHeader".into()), ("GIT_CONFIG_VALUE_0", format!("Authorization: {LOGIN}").into())]))]
#[case::a_prompt(|home: &Path| {
    let prompt = wrote(home, "ask", &format!("#!/bin/sh\ncase $1 in U*) echo x-access-token;; *) echo {TOKEN};; esac\n"))?;
    Ok(vec![("GIT_ASKPASS", prompt.clone().into()), ("SSH_ASKPASS", prompt.into())])
})]
fn a_login_of_the_caller_is_never_used(#[case] caller: fn(&Path) -> Outcome<Variables>) -> Outcome {
    let home = TempDir::new()?;
    hosted(caller(home.path())?, async |hosted| {
        let refused = hosted.checkout(hosted.commit("HEAD")?, None).await;
        assert_matches!(refused, Err(GitHubError::Clone { .. }), "a private repository without a credential");
        assert_eq!((hosted.hosts.state().logins.clone(), fs_err::read_dir(hosted.scratch)?.count()), ([("github.com".to_owned(), None)].into(), 0), "logins sent and folders left");
        Ok(())
    })
}

#[test]
fn a_checkout_dropped_at_any_request_leaves_nothing() -> Outcome {
    hosted([], async |hosted| {
        let source = hosted.commit("HEAD~1")?;
        swept(Fault::KilledBefore, async |line| {
            let checkout = hosted.internet.losing(line, Loss::Closed, line.until_killed(Box::pin(hosted.checkout(source, Some(TOKEN))))).await;
            drop(checkout.transpose()?);
            assert_eq!(fs_err::read_dir(hosted.scratch)?.count(), 0, "folders left");
            Ok(())
        })
        .await
    })
}
