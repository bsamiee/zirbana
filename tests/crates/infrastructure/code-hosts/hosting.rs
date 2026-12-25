use core::iter;
use std::collections::BTreeMap;
use std::env;
use std::ffi::OsString;
use std::path::{Path, PathBuf};

use secrecy::SecretString;
use tempfile::TempDir;
use walkdir::WalkDir;
use zirbana_accounts::Provider;
use zirbana_accounts::http::Client;
use zirbana_accounts_tests::{Internet, Outcome, connected};
use zirbana_code_hosts::{Commit, GitHub, GitHubError};
use zirbana_code_hosts_tests::{CodeHosts, State, committed, git, pull};

// --- [VALUES] --------------------------------------------------------------------------

pub(crate) const ELSEWHERE: &str = "code.example";

// --- [TYPES] ---------------------------------------------------------------------------

pub(crate) struct Hosted<'run> {
    pub internet: &'run Internet,
    pub hosts: &'run CodeHosts,
    pub github: GitHub,
    pub scratch: &'run Path,
}

impl Hosted<'_> {
    pub(crate) fn commit(&self, revision: &str) -> Outcome<Commit> { Ok(self.github.commit(&git(&self.hosts.repository("acme/shop"), &["rev-parse", revision])?)?) }

    pub(crate) async fn checkout(&self, source: Commit, token: Option<&str>) -> Result<TempDir, GitHubError> {
        self.github.checkout(source, token.map(SecretString::from).as_ref(), self.scratch).await
    }
}

// --- [OPERATIONS] ----------------------------------------------------------------------

pub(crate) async fn opened(owner: &str, name: &str) -> Outcome<GitHub> { Ok(GitHub::open(Client::hosted(Provider::Github, "https://api.github.com")?, owner, name).await?) }

pub(crate) fn files(root: &Path) -> Outcome<BTreeMap<PathBuf, Vec<u8>>> {
    let entries = WalkDir::new(root).into_iter().collect::<Result<Vec<_>, _>>()?;
    entries.into_iter().filter(|entry| entry.file_type().is_file()).map(|entry| Ok((entry.path().strip_prefix(root)?.to_owned(), fs_err::read(entry.path())?))).collect()
}

pub(crate) fn hosted(variables: impl IntoIterator<Item = (&'static str, OsString)>, run: impl AsyncFnOnce(Hosted<'_>) -> Outcome) -> Outcome {
    let (folder, scratch) = (TempDir::new()?, TempDir::new()?);
    let elsewhere = format!("https://{ELSEWHERE}/far.git");
    let state = State {
        repositories: vec![("acme/shop", 1_296_269), ("acme/store", 1_296_269), ("acme/lib", 1_296_270)],
        pulls: [(1_347, [pull("7638417db6d59f3c431d3e1f261cc637155684cd", None)].into())].into(),
        redirects: [("https://github.com/acme/moved.git", "https://code.example/far.git")].into(),
        ..State::default()
    };
    let hosts = CodeHosts::new(folder.path(), state);
    let base = committed(&hosts.repository("acme/base"), &[("word", "base\n")], &[])?;
    let lib = committed(&hosts.repository("acme/lib"), &[("word", "lib\n")], &[("base", "../base.git", &base)])?;
    let far = committed(&folder.path().join(ELSEWHERE).join("far.git"), &[("word", "far\n")], &[])?;
    let shop = hosts.repository("acme/shop");
    committed(&shop, &[("word", "first\n")], &[("base", "../base.git", &base), ("lib", "git@github.com:acme/lib.git", &lib), ("far", &elsewhere, &far)])?;
    committed(&shop, &[("word", "second\n")], &[])?;
    connected(hosts.clone(), |internet, runtime| {
        let trusted = env::var_os("SSL_CERT_FILE").map(|file| ("GIT_SSL_CAINFO", file));
        temp_env::with_vars(iter::chain(trusted, variables).map(|(name, value)| (name, Some(value))).collect::<Vec<_>>(), || {
            runtime.block_on(async { run(Hosted { internet, hosts: &hosts, github: opened("acme", "shop").await?, scratch: scratch.path() }).await })
        })
    })
}
