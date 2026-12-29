# [CODE_HOSTS]

`zirbana-code-hosts` reads GitHub branches and pull requests, checks out commits and records deployments. It also reads the GitHub Actions job a program runs in and writes workflows whose jobs sign in to clouds and secret stores. Use nightly Rust, a Tokio runtime with I/O and time enabled and Git 2.49 or later for [`clone --revision`](https://git-scm.com/docs/git-clone).

```rust
use secrecy::SecretString;
use tokio::process::Command;
use zirbana_code_hosts::GitHub;

#[tokio::main]
async fn main() -> Result<(), Box<dyn std::error::Error>> {
    let token = SecretString::from(std::env::var("GITHUB_TOKEN")?);
    let github = GitHub::open(GitHub::client(Some(&token))?, "acme", "shop").await?;
    let head = github.head(github.default_branch()).await?;
    let checkout = github.checkout(head, Some(&token), &std::env::temp_dir()).await?;
    let built = Command::new("make").current_dir(checkout.path()).status().await?;
    let is_latest = github.head(github.default_branch()).await? == head;
    println!("built {}: {}, still the latest: {is_latest}", head.id, built.success());
    Ok(())
}
```

Tokens need to read contents and, for `pull`, pull requests. Public repositories work with `None` in `client` and `checkout`, within GitHub's low limit for anonymous requests. `GitHub::client` reaches the server that `GITHUB_API_URL` names, as Actions sets it, and `https://api.github.com` without it. For GitHub Enterprise Server outside Actions, set it to `https://<host>/api/v3`.

## [01]-[COMMITS]

`GitHub::open` resolves a repository name to its ID and clone URL. `head` and `pull` use the ID across renames. `checkout` rejects a `Commit` with a different repository ID and fetches from the saved clone URL. After a rename, use `GitHub::by_id` to reopen the repository and refresh its clone URL.

`GitHub::commit` turns a pull request’s `head.sha` into a `Commit`, even for a fork. Building a fork gives its code access to everything your process can reach. To exclude forks and deleted repositories, build only when `head.repository.map(|repo| repo.id) == Some(github.id())`.

`origin(folder)` reads the owner and repository name from a local `github.com` clone.

## [02]-[DELIVERY]

`GitHub::merged_pull` finds a merge by commit and base branch across all pages. `GitHub::comment` returns the ID and URL of an existing comment with matching text or posts a new comment. Include a run URL in each plan to distinguish separate runs. GitHub refuses a comment of more than `GitHub::COMMENT_LIMIT` characters. Comments need write access to pull requests.

`GitHub::deployment` records a commit for an environment. Pass a unique task per deployment and reuse it on retries to recover its ID. With `None`, each call creates a deployment and recovery is unavailable. Pass the ID to `deployment_status` with a state and optional log and environment URLs. The latest status must match both URLs, including their absence. An inactive deployment stays inactive. Both calls need write access to deployments.

`commit_status` compares the latest status for a context by state, description and log URL. It needs write access to commit statuses. `workflow_finished` reads a run's conclusion with read access to Actions.

When a writer holds a claim, use `github.clone().fenced(claim.fence())` for its publications. The client asks the claim immediately before each write attempt, including retries after a lookup. A refusal returns `GitHubError::GitHub(ProviderError::NotSent(_))`. Reads can still find an existing publication after the claim ends.

Save the repository ID, the arguments and `PublicationAttempt::Initial` before sending a comment, a deployment or a status. `attempt.begin(save)` stores `Recovery` for the call after this one and returns the attempt to pass now. The client searches once before posting. After a lost reply, it looks for the record up to four times with exponential backoff. Each search, including all its pages and retries, has a 30-second limit. A partial response, ambiguous page numbers or a missing, repeated or skipped page leaves the search incomplete. If recovery fails or finds nothing, the call returns the original `GitHubError::GitHub(ProviderError::Unconfirmed(_))` without posting again.

If a full page has no next link and GitHub has given no last page, the client reads one more page. An empty reply confirms the end. A match recovers the publication. Other results leave the search incomplete.

To resume after an interruption, reopen the repository with `GitHub::by_id` and repeat the saved call with the saved attempt, for example `github.comment(PublicationAttempt::Recovery, pull, &body).await?`. Only four complete misses allow another post. A failed or timed out search leaves the operation pending. `GitHubError::Limited` gives GitHub's retry time. Serialize writes per subject. Concurrent writers and records that stay hidden beyond the search can still cause duplicates.

## [03]-[CHECKOUTS]

`checkout` returns a temporary folder with the files of the commit and of its submodules. Dropping it deletes the folder, so copy out what you built first. A killed process leaves its folder behind.

- Nothing limits the time of a checkout. Set a limit with `tokio::time::timeout`, which stops Git and deletes the folder
- Checkouts have no history or tags, so `git describe` finds nothing
- Git settings, hooks and logins of your user have no effect
- Your token goes to the host of the repository alone. It is used for submodules there too, and needs access to them
- Private submodules on another host make the checkout fail
- Submodules use the commits recorded in each parent, including modules with a different update policy in `.gitmodules`
- Git LFS requires `git-lfs` in `PATH`. Checkout must download all tracked files, including paths excluded by `.lfsconfig`

## [04]-[ACTIONS_JOBS]

`actions::Context::current` describes the GitHub Actions job a program runs in, and returns `None` outside Actions.

```rust
use secrecy::SecretString;
use zirbana_code_hosts::actions::{Context, Event};
use zirbana_code_hosts::{GitHub, GitHubError};

async fn deploy(token: &SecretString) -> Result<(), GitHubError> {
    let Some(job) = Context::current().await? else { return Ok(()) };
    let github = GitHub::by_id(GitHub::client(Some(token))?, job.commit.repository).await?;
    let checkout = github.checkout(job.commit, Some(token), &std::env::temp_dir()).await?;
    let target = match &job.event {
        Event::PullRequestTarget { number } => format!("preview-{number}"),
        _ => "production".to_owned(),
    };
    println!("deploying {} to {target}", checkout.path().display());
    job.set_output("target", &target).await?;
    job.summarize(&format!("Deployed `{}` to `{target}` in [this run]({})", job.commit.id, job.run.url)).await
}
```

- `commit` is the head of the pull request for either pull request event, and `GITHUB_SHA` for every other event
- Reruns keep the event and the commit
- `Event::Push` has no branch for a tag. `Event::Other` holds the name of an event without a case of its own
- `run.url` stays the same across attempts. `run.attempt_url()` leads to the log of this one
- `set_output`, `export` and `add_path` write for later steps and accept values with line breaks
- `summarize` adds Markdown to the summary of the step. The runner drops a summary of more than `Context::SUMMARY_LIMIT` bytes
- Call `mask` on a secret before `export`, so the runner hides it in every log. It writes to standard error and leaves standard output to the program

With `id-token: write`, `zirbana_accounts::github::Identity::actions()?.token(audience)` returns an identity token of the job. The Azure client of that crate takes the same `Identity`.

## [05]-[WORKFLOWS]

`actions::workflow` has the parts of a workflow file. `Display` writes a `Workflow` as JSON, which GitHub reads as YAML.

```rust
#![feature(default_field_values)]

use serde_json::json;
use zirbana_code_hosts::actions::login::Login;
use zirbana_code_hosts::actions::workflow::{Access, Expression, Job, Step, Workflow, escape_pattern};

fn main() {
    let login = Login::Aws { role: Expression::variable("AWS_ROLE_ARN"), region: Expression::variable("AWS_REGION"), audience: None };
    let deploy = Job {
        runs_on: "ubuntu-latest".to_owned(),
        permissions: [("contents".to_owned(), Access::Read), ("id-token".to_owned(), Access::Write)].into(),
        steps: vec![login.into(), Step::run("./deploy production".to_owned())],
        ..
    };
    let push = json!({ "branches": [escape_pattern("release/1.2")] });
    let workflow = Workflow { name: "Deploy".to_owned(), on: [("push".to_owned(), push)].into(), jobs: [("deploy".to_owned(), deploy)].into(), .. };
    print!("{workflow}");
}
```

- Jobs have no permission beyond those they or the workflow state
- `Step::run` uses Bash and stops at the first command that fails, also within a pipeline
- Pass values of an event through `env`. An expression inside a script becomes part of its code
- `escape_pattern` turns a branch name into a filter for that branch alone. `Expression::literal` quotes a text for a condition
- `other` on a workflow, job or step takes any key without a field here, such as `timeout-minutes`

`Login` signs in through OpenID Connect and needs `id-token: write`. Its step is skipped while the role, provider or identity is empty, so one workflow can serve repositories that configure different suppliers.

| [INDEX] | [LOGIN]       | [LATER_STEPS_GET]                                     | [RUNNER_NEEDS]        |
| :-----: | :------------ | :---------------------------------------------------- | :-------------------- |
|  [01]   | `Aws`         | Credentials of the role in the `AWS_*` variables      | Nothing               |
|  [02]   | `GoogleCloud` | Application Default Credentials that renew themselves | Nothing               |
|  [03]   | `Doppler`     | Token in the variable you name                        | Bash, `curl` and `jq` |
|  [04]   | `OpenBao`     | Token in the variable you name                        | Bash, `curl` and `jq` |

- AWS and Google Cloud use the action of the supplier, pinned to a commit
- Google's action keeps its credential file in the workspace until the job ends
- Run `actions/checkout` before Google's action, as a checkout empties the workspace
- Doppler and OpenBao tokens are masked in the log. No token appears in the process list of the runner
- Without an audience, AWS gets `sts.amazonaws.com`, Google Cloud the address of the provider and a store GitHub's default
