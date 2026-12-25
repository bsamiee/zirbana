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

Tokens need to read contents and, for `pull`, pull requests. Public repositories work without `authorized` and with `None` in `checkout`, within GitHub's low limit for anonymous requests. Once a limit is spent, `Limited` says until when. For GitHub Enterprise Server, give the client `https://<host>/api/v3`.

## [01]-[COMMITS]

`Commit` holds an object ID with the ID of its repository. `open` follows a repository to its new name, where a `Commit` you stored stays valid. Later reads go by ID, so a new repository under the old name is never read in its place. `checkout` refuses a `Commit` of another repository with `WrongOrigin`.

`pull` returns a pull request with its base, head, merge commit and creation time. Turn `head.sha` into a `Commit` with `GitHub::commit`. That gives it the ID of the open repository, and GitHub serves the commits of a pull request from a fork there as well. To keep the code of strangers away from your credentials, go on only when `head.repository.map(|held| held.id)` is `Some(github.id())`. A deleted fork is `None`.

`origin(folder)` reads owner and name from the remote `origin` of a clone, and refuses a remote that is not on `github.com`.

## [02]-[CHECKOUTS]

`checkout` returns a temporary folder in the one you pass, with the files of the commit and of its submodules. Dropping it deletes the folder. A failed checkout leaves nothing behind. Dropping the future stops Git and deletes the folder too, so set a limit with `tokio::time::timeout`, as `checkout` has none. Only a killed process leaves its folder.

- Folders hold one commit without history or tags, so `git describe` finds nothing in them
- Settings, attributes, hooks and logins of your user have no effect
- Files in Git LFS need `git-lfs` in `PATH`. Without it, a commit that holds some cannot be checked out
- Your token goes to the host of the repository alone, and stands in no file, argument or error
- Submodules on that host use the token, also those stated with an SSH or `git://` address. The token needs access to them
- Submodules elsewhere are fetched without a login over `https`, `http` or `git`. A private one makes the checkout fail
- With a token, a redirect of that host is refused. State the present address of a renamed submodule
