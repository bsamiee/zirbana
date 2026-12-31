#![feature(default_field_values)]

use core::iter;
use std::{env, ffi::OsString, path::Path};

use secrecy::SecretString;
use tempfile::TempDir;
use zirbana_accounts::{Provider, http::Client};
use zirbana_accounts_tests::{Internet, Outcome, connected, online};
use zirbana_code_hosts::Commit;
use zirbana_code_hosts::github::{GitHub, GitHubError, RepositoryName};
use zirbana_code_hosts_tests::{CodeHosts, State, committed, git};

// --- [MODULES] -------------------------------------------------------------------------

mod actions;
mod checkout;
mod deployments;
mod github;
mod publications;

// --- [FIXTURES] ------------------------------------------------------------------------

const REPOSITORY: u64 = 1_296_269;
const COMMIT: &str = "7638417db6d59f3c431d3e1f261cc637155684cd";
const SUBMODULE_HOST: &str = "code.example";

struct Repository<'run> {
    internet: &'run Internet,
    hosts: &'run CodeHosts,
    github: GitHub,
    scratch: &'run Path,
}

impl Repository<'_> {
    fn commit(&self, revision: &str) -> Outcome<Commit> { Ok(Commit { repository: self.github.id(), id: git(&self.hosts.repository("acme/shop"), &["rev-parse", revision])?.parse()? }) }

    async fn checkout(&self, commit: Commit, token: Option<&str>) -> Result<TempDir, GitHubError> { self.github.checkout(commit, token.map(SecretString::from).as_ref(), self.scratch).await }
}

async fn open(name: &str) -> Result<GitHub, GitHubError> {
    let name = RepositoryName { owner: "acme".to_owned(), name: name.to_owned() };
    GitHub::open(Client::hosted(Provider::Github, "https://api.github.com")?, &name).await
}

fn with_api(state: State, run: impl AsyncFnOnce(&Internet, &CodeHosts, &GitHub, Commit) -> Outcome) -> Outcome {
    let hosts = CodeHosts::without_repositories(State { repositories: vec![("acme/shop", REPOSITORY), ("acme/store", REPOSITORY)], ..state });
    online(hosts.clone(), async |internet| {
        let github = open("shop").await?;
        run(internet, &hosts, &github, Commit { repository: github.id(), id: COMMIT.parse()? }).await
    })
}

fn with_repository(variables: impl IntoIterator<Item = (&'static str, OsString)>, run: impl AsyncFnOnce(Repository<'_>) -> Outcome) -> Outcome {
    let (folder, scratch) = (TempDir::new()?, TempDir::new()?);
    let remote = format!("https://{SUBMODULE_HOST}/far.git");
    let state = State {
        repositories: vec![("acme/shop", REPOSITORY), ("acme/lib", REPOSITORY + 1)],
        redirects: [("https://github.com/acme/moved.git", "https://code.example/far.git")].into(),
        ..State::default()
    };
    let hosts = CodeHosts::new(folder.path(), state);
    let base = committed(&hosts.repository("acme/base"), &[("word", "base\n")], &[])?;
    let lib = committed(&hosts.repository("acme/lib"), &[("word", "lib\n")], &[("base", "../base.git", &base)])?;
    let far = committed(&folder.path().join(SUBMODULE_HOST).join("far.git"), &[("word", "far\n")], &[])?;
    let shop = hosts.repository("acme/shop");
    committed(&shop, &[("word", "first\n")], &[("base", "../base.git", &base), ("lib", "git@github.com:acme/lib.git", &lib), ("far", &remote, &far)])?;
    committed(&shop, &[("word", "second\n")], &[])?;
    connected(hosts.clone(), |internet, runtime| {
        let trusted = env::var_os("SSL_CERT_FILE").map(|file| ("GIT_SSL_CAINFO", file));
        let environment = iter::chain(trusted, variables).map(|(name, value)| (name, Some(value))).collect::<Vec<_>>();
        temp_env::with_vars(environment, || runtime.block_on(async { run(Repository { internet, hosts: &hosts, github: open("shop").await?, scratch: scratch.path() }).await }))
    })
}
