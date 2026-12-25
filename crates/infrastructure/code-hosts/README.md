# [CODE_HOSTS]

`zirbana-code-hosts` reads branches and pull requests of a GitHub repository and checks out one exact commit. Use it to build what a branch holds at the moment you decide, and to notice when the branch moves on. It needs a nightly Rust toolchain, a Tokio runtime with I/O enabled, and Git 2.32 or later in `PATH`.

```rust
use secrecy::{ExposeSecret, SecretString};
use tokio::process::Command;
use zirbana_accounts::Provider;
use zirbana_accounts::http::Client;
use zirbana_code_hosts::GitHub;

#[tokio::main]
async fn main() -> Result<(), Box<dyn std::error::Error>> {
    let token = SecretString::from(std::env::var("GITHUB_TOKEN")?);
    let client = Client::hosted(Provider::Github, "https://api.github.com")?.authorized("Bearer", token.expose_secret())?;
    let github = GitHub::open(client, "acme", "shop").await?;
    let head = github.head(github.default_branch()).await?;
    let checkout = github.checkout(head, Some(&token), &std::env::temp_dir()).await?;
    let built = Command::new("make").current_dir(checkout.path()).status().await?;
    let is_latest = github.head(github.default_branch()).await? == head;
    println!("built {}: {}, still the latest: {is_latest}", head.id, built.success());
    Ok(())
}
```

Tokens need to read contents and, for `pull`, pull requests. Public repositories work without `authorized` and with `None` in `checkout`, within GitHub's low limit for anonymous requests. For GitHub Enterprise Server, give the client `https://<host>/api/v3`.

## [01]-[COMMITS]

Each `Commit` holds the ID of its repository and stays valid when the repository is renamed. A new repository under the old name is never read in its place.

`pull` returns a pull request, and `GitHub::commit` turns its `head.sha` into a `Commit` you can check out, also when it comes from a fork. A fork holds the code of strangers, and building it runs that code with whatever your process can reach. Go on only when `head.repository.map(|held| held.id)` is `Some(github.id())`.

`origin(folder)` reads owner and name of the repository from a clone of `github.com`.

## [02]-[CHECKOUTS]

`checkout` returns a temporary folder with the files of the commit and of its submodules. Dropping it deletes the folder, so copy out what you built first. A killed process leaves its folder behind.

- Nothing limits the time of a checkout. Set a limit with `tokio::time::timeout`, which stops Git and deletes the folder
- Checkouts have no history or tags, so `git describe` finds nothing
- Git settings, hooks and logins of your user have no effect
- Your token goes to the host of the repository alone. It is used for submodules there too, and needs access to them
- Private submodules on another host make the checkout fail
- Files in Git LFS need `git-lfs` in `PATH`, or the checkout fails
