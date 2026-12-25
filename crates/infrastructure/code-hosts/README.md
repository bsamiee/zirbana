# [CODE_HOSTS]

`zirbana-code-hosts` reads a repository on GitHub and checks out one exact commit of it. Use it to build what a branch or pull request holds at the time of a decision, and to notice when either moves on.

```rust
use core::time::Duration;

use secrecy::{ExposeSecret, SecretString};
use zirbana_accounts::Provider;
use zirbana_accounts::http::Client;
use zirbana_code_hosts::{GitHub, GitHubError};

async fn build(token: &SecretString, build: impl AsyncFn(&std::path::Path)) -> Result<bool, GitHubError> {
    let client = Client::hosted(Provider::Github, "https://api.github.com")?.authorized("Bearer", token.expose_secret())?;
    let github = GitHub::open(client, "acme", "shop").await?;
    let head = github.head(github.default_branch()).await?;
    let checkout = github.checkout(head, Some(token), &std::env::temp_dir(), Duration::from_secs(10)).await?;
    build(checkout.path()).await;
    Ok(github.head(github.default_branch()).await? == head)
}
```

- `Commit` names a commit together with the ID of its repository, so a renamed or replaced repository is never mistaken for the original
- `pull` returns a pull request with its base, head, merge commit and creation time. A head whose repository is gone has no commit
- `open` follows a repository to its new name
- `checkout` fetches one commit and its submodules without the configuration, hooks or credentials of the caller. Dropping it removes the folder
- The token goes to the repository's own host alone. Submodules that name this host by SSH come over HTTPS with it
- `origin` reads the owner and name of the repository a checkout was cloned from
