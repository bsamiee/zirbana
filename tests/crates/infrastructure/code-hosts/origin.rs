use core::assert_matches;

use rstest::rstest;
use tempfile::TempDir;
use zirbana_accounts_tests::Outcome;
use zirbana_code_hosts::{GitHubError, origin};
use zirbana_code_hosts_tests::git;

// --- [TESTS] ---------------------------------------------------------------------------

#[rstest]
#[case::https("https://github.com/acme/shop.js.git")]
#[case::page("https://github.com/acme/shop.js")]
#[case::trailing_slash("https://github.com/acme/shop.js/")]
#[case::login("https://x-access-token:ghs_1@github.com/acme/shop.js.git")]
#[case::ssh("git@github.com:acme/shop.js.git")]
#[case::ssh_url("ssh://git@github.com/acme/shop.js.git")]
#[case::ssh_over_port_443("ssh://git@ssh.github.com:443/acme/shop.js.git")]
#[case::git("git://github.com/acme/shop.js.git")]
#[case::mixed_case_host("https://GitHub.com/acme/shop.js.git")]
#[case::other_host("https://gitlab.com/acme/shop.git", None)]
#[case::host_suffix("https://notgithub.com/acme/shop.git", None)]
#[case::host_prefix("git@github.com.example:acme/shop.git", None)]
#[case::host_in_the_path("https://code.example/github.com/acme/shop.git", None)]
#[case::folder("/srv/github.com/acme/shop.git", None)]
#[case::owner_alone("https://github.com/acme", None)]
#[case::pull_request_page("https://github.com/acme/shop/pull/3", None)]
fn repository_from_a_subdirectory(#[case] url: &str, #[case(default(Some(("acme", "shop.js"))))] expected: Option<(&str, &str)>) -> Outcome {
    let folder = TempDir::new()?;
    git(folder.path(), &["init", "--quiet"])?;
    git(folder.path(), &["remote", "add", "origin", url])?;
    let inner = folder.path().join("apps/web");
    fs_err::create_dir_all(&inner)?;
    let result = origin(&inner);
    match expected {
        Some((owner, name)) => assert_eq!(result?, (owner.to_owned(), name.to_owned()), "{url}"),
        None => assert_matches!(result, Err(GitHubError::Origin), "{url}"),
    }
    Ok(())
}
