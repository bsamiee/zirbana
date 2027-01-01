#![feature(default_field_values)]

use core::iter;
use std::sync::Arc;
use std::{env, ffi::OsString, path::Path};

use http::{HeaderValue, StatusCode, header::LOCATION};
use secrecy::SecretString;
use serde_json::json;
use tempfile::TempDir;
use zirbana_accounts_tests::{Bytes, Cloud, Internet, Objects, Outcome, Reply, Request, Shelf, connected, online, reply};
use zirbana_code_hosts::Commit;
use zirbana_code_hosts::github::actions::Run;
use zirbana_code_hosts::github::{GitHub, GitHubError, RepositoryName};
use zirbana_code_hosts_tests::{CodeHosts, TOKEN, committed, git};

// --- [MODULES] -------------------------------------------------------------------------

mod actions;
mod checkout;
mod deployments;
mod github;
mod publications;

// --- [VALUES] --------------------------------------------------------------------------

const REPOSITORY: u64 = 1_296_269;
const SHOP: &str = "repositories/1296269";
const COMMIT: &str = "7638417db6d59f3c431d3e1f261cc637155684cd";
const SUBMODULE_HOST: &str = "code.example";

// --- [TYPES] ---------------------------------------------------------------------------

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

// --- [OPERATIONS] ----------------------------------------------------------------------

fn run(id: u64) -> Outcome<Run> { Ok(Run { id: id.try_into()?, attempt: 2_u64.try_into()?, url: format!("https://github.com/acme/shop/actions/runs/{id}").parse()? }) }

async fn open(name: &str) -> Result<GitHub, GitHubError> {
    let name = RepositoryName { owner: "acme".to_owned(), name: name.to_owned() };
    GitHub::open(GitHub::client(Some(&SecretString::from(TOKEN)))?, &name).await
}

fn shop(prepare: impl Fn(&mut Objects) + Send + Sync + 'static) -> Shelf {
    Shelf::github(move |objects| {
        objects.stock(SHOP, &json!({}));
        prepare(objects);
    })
}

fn with_api(shelf: Shelf, run: impl AsyncFnOnce(&Internet, &Shelf, &GitHub, Commit) -> Outcome) -> Outcome {
    let shelf = Arc::new(shelf);
    online(Arc::clone(&shelf), async |internet| {
        let github = open("shop").await?;
        run(internet, &shelf, &github, Commit { repository: github.id(), id: COMMIT.parse()? }).await
    })
}

fn with_repository(variables: impl IntoIterator<Item = (&'static str, OsString)>, run: impl AsyncFnOnce(Repository<'_>) -> Outcome) -> Outcome {
    let (folder, scratch) = (TempDir::new()?, TempDir::new()?);
    let remote = format!("https://{SUBMODULE_HOST}/far.git");
    let hosts = CodeHosts::new(folder.path(), |objects| objects.stock(SHOP, &json!({})));
    let base = committed(&hosts.repository("acme/base"), &[("word", "base\n")], &[])?;
    let lib = committed(&hosts.repository("acme/lib"), &[("word", "lib\n")], &[("base", "../base.git", &base)])?;
    let far = committed(&folder.path().join(SUBMODULE_HOST).join("far.git"), &[("word", "far\n")], &[])?;
    let shop = hosts.repository("acme/shop");
    committed(&shop, &[("word", "first\n")], &[("base", "../base.git", &base), ("lib", "git@github.com:acme/lib.git", &lib), ("far", &remote, &far)])?;
    committed(&shop, &[("word", "second\n")], &[])?;
    connected(hosts.clone().answering(usize::MAX, moved), |internet, runtime| {
        let trusted = env::var_os("SSL_CERT_FILE").map(|file| ("GIT_SSL_CAINFO", file));
        let environment = iter::chain(trusted, variables).map(|(name, value)| (name, Some(value))).collect::<Vec<_>>();
        temp_env::with_vars(environment, || runtime.block_on(async { run(Repository { internet, hosts: &hosts, github: open("shop").await?, scratch: scratch.path() }).await }))
    })
}

fn moved(request: &Request<Bytes>) -> Option<Reply> {
    let rest = request.uri().path_and_query()?.as_str().strip_prefix("/acme/moved.git")?;
    let mut redirect = reply(StatusCode::MOVED_PERMANENTLY, "");
    redirect.headers_mut().insert(LOCATION, HeaderValue::from_str(&format!("https://{SUBMODULE_HOST}/far.git{rest}")).ok()?);
    Some(redirect)
}
