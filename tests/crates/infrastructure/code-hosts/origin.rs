use core::assert_matches;

use rstest::rstest;
use tempfile::TempDir;
use zirbana_accounts_tests::Outcome;
use zirbana_code_hosts::{GitHubError, origin};
use zirbana_code_hosts_tests::git;

// --- [FIXTURES] ------------------------------------------------------------------------

fn cloned(url: &str) -> Outcome<(TempDir, Result<(String, String), GitHubError>)> {
    let folder = TempDir::new()?;
    git(folder.path(), &["init", "--quiet"])?;
    git(folder.path(), &["remote", "add", "origin", url])?;
    let inner = folder.path().join("apps/web");
    fs_err::create_dir_all(&inner)?;
    let read = origin(&inner);
    Ok((folder, read))
}

// --- [TESTS] ---------------------------------------------------------------------------

#[rstest]
#[case::https("https://github.com/acme/shop.js.git")]
#[case::page("https://github.com/acme/shop.js")]
#[case::page_with_a_slash("https://github.com/acme/shop.js/")]
#[case::login("https://x-access-token:ghs_1@github.com/acme/shop.js.git")]
#[case::ssh("git@github.com:acme/shop.js.git")]
#[case::ssh_url("ssh://git@github.com/acme/shop.js.git")]
#[case::ssh_through_the_https_port("ssh://git@ssh.github.com:443/acme/shop.js.git")]
#[case::git("git://github.com/acme/shop.js.git")]
#[case::host_in_capitals("https://GitHub.com/acme/shop.js.git")]
fn a_remote_of_github_names_its_owner_and_repository(#[case] url: &str) -> Outcome {
    let (_folder, read) = cloned(url)?;
    assert_eq!(read?, ("acme".to_owned(), "shop.js".to_owned()), "{url}");
    Ok(())
}

#[rstest]
#[case::other_host("https://gitlab.com/acme/shop.git")]
#[case::host_ending_alike("https://notgithub.com/acme/shop.git")]
#[case::host_beginning_alike("git@github.com.example:acme/shop.git")]
#[case::host_in_the_path("https://code.example/github.com/acme/shop.git")]
#[case::folder("/srv/github.com/acme/shop.git")]
#[case::owner_alone("https://github.com/acme")]
#[case::page_of_a_repository("https://github.com/acme/shop/pull/3")]
fn a_remote_that_names_no_repository_of_github_is_refused(#[case] url: &str) -> Outcome {
    let (_folder, read) = cloned(url)?;
    assert_matches!(read, Err(GitHubError::Origin), "{url}");
    Ok(())
}
