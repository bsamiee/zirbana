# [CODE_HOSTS]

`zirbana-code-hosts` reads GitHub branches and pull requests, checks out commits and records deployments. Use nightly Rust, a Tokio runtime with I/O and time enabled and Git 2.49 or later for [`clone --revision`](https://git-scm.com/docs/git-clone).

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

`GitHub::open` resolves a repository name to its ID and clone URL. `head` and `pull` use the ID across renames. `checkout` rejects a `Commit` with a different repository ID and fetches from the saved clone URL. After a rename, use `GitHub::by_id` to reopen the repository and refresh its clone URL.

`GitHub::commit` turns a pull request’s `head.sha` into a `Commit`, even for a fork. Building a fork gives its code access to everything your process can reach. To exclude forks and deleted repositories, build only when `head.repository.map(|repo| repo.id) == Some(github.id())`.

`origin(folder)` reads the owner and repository name from a local `github.com` clone.

## [02]-[DELIVERY]

`GitHub::merged_pull` finds a merge by commit and base branch across all pages. `GitHub::comment` returns an existing comment ID for matching text or posts a new comment. Include a run URL in each plan to distinguish separate runs. Comments need write access to pull requests.

`GitHub::deployment` records a commit for an environment. Pass a unique task per deployment and reuse it on retries to recover its ID. With `None`, each call creates a deployment and recovery is unavailable. Pass the ID to `deployment_status` with a state and optional log and environment URLs. The latest status must match both URLs, including their absence. An inactive deployment stays inactive. Both calls need write access to deployments.

`commit_status` compares the latest status for a context by state, description and log URL. It needs write access to commit statuses. `workflow_finished` reads a run's conclusion with read access to Actions.

When a writer holds a claim, use `github.clone().fenced(claim.fence())` for its publications. The client asks the claim immediately before each write attempt, including retries after a lookup. A refusal returns `GitHubError::GitHub(ProviderError::NotSent(_))`. Reads can still find an existing publication after the claim ends.

Save the repository ID and the arguments before sending a comment, a deployment or a status. Record the submission and pass `PublicationAttempt::Initial` as the first argument on the first call. The client searches once before posting. After a lost reply, it looks for the record up to four times with exponential backoff. Each search, including all its pages and retries, has a 30-second limit. A partial response, ambiguous page numbers or a missing, repeated or skipped page leaves the search incomplete. If recovery fails or finds nothing, the call returns the original `GitHubError::GitHub(ProviderError::Unconfirmed(_))` without posting again.

If a full page has no next link and GitHub has given no last page, the client reads one more page. An empty reply confirms the end. A match recovers the publication. Other results leave the search incomplete.

To resume a recorded submission after an interruption, reopen the repository with `GitHub::by_id` and repeat the saved call with `PublicationAttempt::Recovery`, for example `github.comment(PublicationAttempt::Recovery, pull, &body).await?`. Only four complete misses allow another post. A failed or timed out search leaves the operation pending. `GitHubError::Limited` gives GitHub's retry time. Serialize writes per subject. Concurrent writers and records that stay hidden beyond the search can still cause duplicates.

## [03]-[CHECKOUTS]

`checkout` returns a temporary folder with the files of the commit and of its submodules. Dropping it deletes the folder, so copy out what you built first. A killed process leaves its folder behind.

- Nothing limits the time of a checkout. Set a limit with `tokio::time::timeout`, which stops Git and deletes the folder
- Checkouts have no history or tags, so `git describe` finds nothing
- Git settings, hooks and logins of your user have no effect
- Your token goes to the host of the repository alone. It is used for submodules there too, and needs access to them
- Private submodules on another host make the checkout fail
- Submodules use the commits recorded in each parent, including modules with a different update policy in `.gitmodules`
- Git LFS requires `git-lfs` in `PATH`. Checkout must download all tracked files, including paths excluded by `.lfsconfig`
