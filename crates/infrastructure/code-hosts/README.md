# [CODE_HOSTS]

`zirbana-code-hosts` reads GitHub branches and pull requests. Build an exact commit, then compare it with the branch head to detect new pushes. Use nightly Rust, a Tokio runtime with I/O enabled and Git 2.32 or later in `PATH`.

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

`GitHub::open` resolves a repository name to its ID and clone URL. `head` and `pull` use the ID across renames. `checkout` rejects a `Commit` with a different repository ID and fetches from the saved clone URL. After a rename, reopen the repository under its new name to refresh that URL.

`GitHub::commit` turns a pull request’s `head.sha` into a `Commit`, even for a fork. Building a fork gives its code access to everything your process can reach. To exclude forks and deleted repositories, build only when `head.repository.map(|repo| repo.id) == Some(github.id())`.

`origin(folder)` reads the owner and repository name from a local `github.com` clone.

## [02]-[CHECKOUTS]

`checkout` returns a temporary folder with the files of the commit and of its submodules. Dropping it deletes the folder, so copy out what you built first. A killed process leaves its folder behind.

- Nothing limits the time of a checkout. Set a limit with `tokio::time::timeout`, which stops Git and deletes the folder
- Checkouts have no history or tags, so `git describe` finds nothing
- Git settings, hooks and logins of your user have no effect
- Your token goes to the host of the repository alone. It is used for submodules there too, and needs access to them
- Private submodules on another host make the checkout fail
- Files in Git LFS need `git-lfs` in `PATH`, or the checkout fails
