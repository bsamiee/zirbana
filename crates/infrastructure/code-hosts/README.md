# [CODE_HOSTS]

`zirbana-code-hosts` checks out commits of any Git host, reads GitHub branches and pull requests, and records comments, deployments, commit statuses and checks there without repeating one. It also reads the GitHub Actions job a program runs in and writes workflows whose jobs sign in to clouds and secret stores. Use nightly Rust, a Tokio runtime with I/O and time enabled and Git 2.49 or later for [`clone --revision`](https://git-scm.com/docs/git-clone).

```rust
use secrecy::SecretString;
use tokio::process::Command;
use zirbana_code_hosts::github::{GitHub, RepositoryName};

#[tokio::main]
async fn main() -> Result<(), Box<dyn std::error::Error>> {
    let token = SecretString::from(std::env::var("GITHUB_TOKEN")?);
    let shop = RepositoryName { owner: "acme".to_owned(), name: "shop".to_owned() };
    let github = GitHub::open(Some(token), &shop).await?;
    let head = github.head(github.default_branch()).await?;
    let checkout = github.checkout(head, &std::env::temp_dir()).await?;
    let built = Command::new("make").current_dir(checkout.path()).status().await?;
    let is_latest = github.head(github.default_branch()).await? == head;
    println!("built {}: {}, still the latest: {is_latest}", head.id, built.success());
    Ok(())
}
```

Tokens need to read contents and, for `pull` and `merged_pulls`, pull requests. Public repositories work with `None` in place of the token, within GitHub's low limit for anonymous requests. Requests go to the server that `GITHUB_API_URL` names, as Actions sets it, and `https://api.github.com` without it. For GitHub Enterprise Server outside Actions, set it to `https://<host>/api/v3`.

Each request names version `2026-03-10` of the REST API. `GitHubError::Limited` says until when GitHub takes no further requests. When GitHub names no time, that is one minute later, as its [rate limits](https://docs.github.com/en/rest/using-the-rest-api/rate-limits-for-the-rest-api#exceeding-the-rate-limit) ask for. `GitHubError::kind` tells a failure that can pass from one that needs another right or input.

## [01]-[COMMITS]

`GitHub::open` resolves a repository name to its ID and clone URL. All later requests use the ID, so they follow a rename. Every operation on a `Commit` refuses one of another repository. `checkout` fetches from the saved clone URL. After a rename, use `GitHub::by_id` to reopen the repository and refresh it.

`Commit { repository: github.id(), id: pull.head.sha }` names the head of a pull request, even for a fork. Building a fork gives its code access to everything your process can reach. To exclude forks and deleted repositories, build only when `head.repository.map(|repo| repo.id) == Some(github.id())`.

`GitHub::merged_pulls` returns the pull requests that brought commits into a branch. Merge queues push a whole group at once, so pass `job.commit` with `job.event.commits()` as the earlier ones. It starts at the newest one, leaves out what a pull request it found already brought, and stops after 100 commits, as a token of Actions has 1,000 requests an hour.

`RepositoryName::origin(folder)` reads the owner and name from a local clone of `github.com`, and `RepositoryName::from_address` from the address of a remote.

## [02]-[DELIVERY]

| [INDEX] | [OPERATION]         | [RECORDS]                                      | [FINDS_AN_EARLIER_ONE_BY]      | [TOKEN_WRITES]  |
| :-----: | :------------------ | :--------------------------------------------- | :----------------------------- | :-------------- |
|  [01]   | `comment`           | Comment on a pull request                      | Text                           | Pull requests   |
|  [02]   | `deployment`        | Commit for an environment                      | Commit, environment and `task` | Deployments     |
|  [03]   | `deployment_status` | State of a deployment, with a reason and links | Latest status, in all fields   | Deployments     |
|  [04]   | `commit_status`     | State of a commit under a context              | Latest one of the context      | Commit statuses |
|  [05]   | `check`             | Check run of a commit, with a summary          | Name and `external_id`         | Checks          |

GitHub takes no idempotency key for any of them, so a reply that got lost can hide a record that exists. Each operation looks for the record first and returns it. For a check, it brings the run that exists to the state you pass. When its own reply gets lost, it looks again, up to four times over seven seconds, and posts nothing more. If the record does not show, the call returns `GitHubError::GitHub(ProviderError::Unconfirmed(_))`.

`Attempt` says what the caller knows. `First` looks once before it posts. `Repeated` looks up to four times, for a call that may have gone out before the program ended. Somebody has to remember that across the restart:
- In Actions, GitHub does. `Attempt::from(&job.run)` is `Repeated` from the second attempt of a run on
- Elsewhere, save `Publication::Pending(Attempt::First)`. `publication.publish(save, post)` saves before and after it posts, and answers once it has

```rust
use zirbana_code_hosts::github::actions::Context;
use zirbana_code_hosts::github::{Attempt, Deployment, DeploymentState, DeploymentStatus, DeploymentTier, GitHub, GitHubError};

async fn announce(github: &GitHub, job: &Context, environment: &str) -> Result<(), GitHubError> {
    let task = format!("deploy:{}:{}", job.run.id, job.run.attempt);
    let preview = Deployment { environment, task: &task, tier: Some(DeploymentTier::Transient), .. };
    let id = github.deployment(Attempt::First, job.commit, preview).await?;
    let deployed = DeploymentStatus { state: DeploymentState::Success, log: Some(job.run.attempt_url()), .. };
    github.deployment_status(Attempt::First, id, &deployed).await?;
    github.deactivate(environment, Some(id), None).await
}
```

- Give each deployment a `task` of its own, and the same one when you repeat the call. Runs that deploy again on a rerun put their attempt into it
- Include the URL of the run in a comment to tell the runs apart
- `edit_comment` replaces the text of a comment you have the ID of
- Give a check the same `external_id` in every state, and `Repeated` once it exists
- Checks need the token of a GitHub App, such as that of an Actions job
- Without a `tier`, GitHub counts an environment called `production` as the one that visitors use, and no other
- After a success, GitHub deactivates earlier deployments of an environment by itself, except for `Production` and `Transient`
- For those, call `deactivate`. It goes back from the replacement to the first inactive deployment, as each one it looks at costs a request
- Older ones can be active behind it when somebody else ended that one. `deployments` streams all of them, and `deployment_status` ends one
- Failed deployments keep their state, as they do when GitHub deactivates earlier ones by itself
- Inactive deployments stay inactive. A status that arrives later changes nothing
- When an earlier version serves again, record a new deployment of its commit
- When the link to the next page is broken or repeats a page, the outcome stays open and nothing is posted
- Serialize the writes to one subject. Concurrent writers, or a record that stays hidden for longer than the search, can still leave a duplicate
- GitHub refuses a comment of more than `GitHub::COMMENT_LIMIT` characters, and the reason of a status beyond `GitHub::DESCRIPTION_LIMIT`

When a writer holds a claim, use `github.clone().fenced(claim)` for its publications, with a closure that answers whether the claim still holds. The client asks it right before each write. A refusal returns `GitHubError::GitHub(ProviderError::NotSent(_))`. Reads can still find an existing record after the claim ends.

`has_ended` reads whether an attempt of a workflow run has a conclusion, with read access to Actions. A run that somebody deleted has ended too.

### [02.1]-[DEPLOYMENTS_OF_ACTIONS]

Jobs with an `environment` get a deployment from Actions, which ends it with the job. Such a deployment has the task `deploy` and no payload. It says `success` when the job succeeds, and earlier deployments of the environment become inactive, also those of `production`.

`deployments` streams what an environment has, newest first, each with its latest status, or `Pending` while it has none. Use it to learn which commit an environment runs, or to post a status for a deployment that Actions made:

```rust
use std::pin::pin;

use futures::TryStreamExt;
use zirbana_code_hosts::Commit;
use zirbana_code_hosts::github::{Attempt, DeploymentState, DeploymentStatus, GitHub, GitHubError};

async fn finish(github: &GitHub, released: Commit, log: &url::Url) -> Result<(), GitHubError> {
    let newest = pin!(github.deployments("production")).try_next().await?;
    match newest.filter(|deployment| deployment.commit == released) {
        Some(deployment) => github.deployment_status(Attempt::Repeated, deployment.id, &DeploymentStatus { state: DeploymentState::Success, log: Some(log.clone()), .. }).await,
        None => Ok(()),
    }
}
```

Releases can go on after the job that began them, as when one waits for a person. To show that, post `DeploymentState::InProgress` with the reason in the same way, for the deployment whose `status.log` is `job.run.url` or an address below it, as the one of run 17 also begins that of run 173. Do it from a [job behind the first one](#05-workflows), as Actions overwrites what a job says about its own deployment. Actions can take some seconds to end that deployment, so read `deployments` again until its `state.is_final()`.

`DeploymentState::Other` holds a state that Actions alone gives, such as `waiting` before a reviewer has answered.

## [03]-[CHECKOUTS]

`checkout` returns a temporary folder with the files of the commit and of its submodules. Dropping it deletes the folder, so copy out what you built first. A killed process leaves its folder behind.

- Nothing limits the time of a checkout. Set a limit with `tokio::time::timeout`, which stops Git and deletes the folder
- Checkouts have no history or tags, so `git describe` finds nothing
- Git settings, hooks and logins of your user have no effect
- Your token goes to the host of the repository alone, through a credential helper. Submodules there use it too, so it needs access to them
- With a token, redirects from that host make the checkout fail, also after a rename of a submodule's repository
- Private submodules on another host make the checkout fail
- Submodules use the commits recorded in each parent, including modules with a different update policy in `.gitmodules`
- Git LFS requires `git-lfs` in `PATH`. Checkout must download all tracked files, including paths excluded by `.lfsconfig`

`Remote` does the same for any other host. Give it the clone URL, a user name with its token (`oauth2` at GitLab) and SSH addresses under which `.gitmodules` may name that host, apart from the usual ones.

## [04]-[ACTIONS_JOBS]

`github::actions::Context::current` describes the GitHub Actions job a program runs in, and returns `None` outside Actions.

```rust
use secrecy::SecretString;
use zirbana_code_hosts::github::actions::{Context, Event};
use zirbana_code_hosts::github::{GitHub, GitHubError};

async fn deploy(token: SecretString) -> Result<(), GitHubError> {
    let Some(job) = Context::current().await? else { return Ok(()) };
    let github = GitHub::by_id(Some(token), job.commit.repository).await?;
    let checkout = github.checkout(job.commit, &std::env::temp_dir()).await?;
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
- `Event::Push` has the pushed commits, oldest first, and no branch for a tag
- `Event::MergeGroup` names the branch a merge queue wants to merge into. `commit` then holds the changes of every pull request in the group
- `Event::WorkflowDispatch` has the inputs as text. Take them from here rather than through an expression in a script
- `Event::Other` holds the name of an event without a case of its own
- `run.url` stays the same across attempts. `run.attempt_url()` leads to the log of this one
- `set_output` and `export` write for later steps and accept values with line breaks
- `summarize` adds Markdown to the summary of the step. The runner drops a summary of more than `Context::SUMMARY_LIMIT` bytes
- `mask` hides a value in every log, over standard error, and leaves standard output to the program. Call it before you `export` a secret

With `id-token: write`, `zirbana_accounts::github::Identity::actions()?.token(audience)` returns an identity token of the job. The Azure client of that crate takes the same `Identity`.

## [05]-[WORKFLOWS]

`github::actions::workflow` has the parts of a workflow file. `Display` writes a `Workflow` as JSON, which GitHub reads as YAML. This one deploys and, when the release still waits, has a second job say so:

```rust
#![feature(default_field_values)]

use zirbana_code_hosts::github::actions::login::Login;
use zirbana_code_hosts::github::actions::workflow::{Access, Concurrency, Environment, Expression, Job, Step, Trigger, Triggers, Workflow, escape_pattern};

fn main() {
    let login = Login::Aws { role: Expression::variable("AWS_ROLE_ARN"), region: Expression::variable("AWS_REGION"), audience: None };
    let deploy = Job {
        runs_on: "ubuntu-latest".into(),
        environment: Some(Environment { name: "production".to_owned(), .. }),
        concurrency: Some(Concurrency { group: "production".to_owned(), .. }),
        permissions: [("contents".to_owned(), Access::Read), ("id-token".to_owned(), Access::Write)].into(),
        outputs: [("waits_for".to_owned(), Expression::context("steps.deploy.outputs.waits_for"))].into(),
        steps: vec![login.into(), Step { id: Some("deploy".to_owned()), ..Step::run("./deploy production".to_owned()) }],
        ..
    };
    let reason = Expression::context("needs.deploy.outputs.waits_for");
    let hold = Job {
        needs: vec!["deploy".to_owned()],
        condition: Some(reason.is_set()),
        runs_on: "ubuntu-latest".into(),
        permissions: [("contents".to_owned(), Access::Read), ("deployments".to_owned(), Access::Write)].into(),
        steps: vec![Step { env: [("REASON".to_owned(), reason.embedded())].into(), ..Step::run("./deploy hold production".to_owned()) }],
        ..
    };
    let on = Triggers { push: Some(Trigger { branches: vec![escape_pattern("release/1.2")], .. }), .. };
    let workflow = Workflow { name: "Deploy".to_owned(), on, jobs: [("deploy".to_owned(), deploy), ("hold".to_owned(), hold)].into(), .. };
    print!("{workflow}");
}
```

- Jobs have no permission beyond those they or the workflow state
- Jobs read an output through `needs`, which has to name the job that sets it. Without that, GitHub reads the output as empty
- `runs_on` takes one label as text, a list of labels that all have to match, or a runner group with labels of its own
- `Environment` applies protection rules and records a deployment. With `deployment: false` there is none, and a custom protection rule fails the job
- `Concurrency` keeps one waiting job per group and cancels an older one that still waits
- `Queue::Max` keeps up to 100 waiting. `Queue::CancelInProgress` also ends the job that runs
- `Step::run` uses Bash and stops at the first command that fails, also within a pipeline
- Pass values of an event through `env`. An expression inside a script becomes part of its code
- Join expressions with `&`, `|` and `!`. As in GitHub's `||`, `a | b` is also `b` where `a` is empty
- `Expression::context` takes any property, such as `github.event_name`, and `Expression::call` any function, such as `case` or `cancelled`
- `escape_pattern` turns a branch name into a filter for that branch alone. `Expression::literal` quotes a text for a condition
- `other` on a workflow, trigger, job or step takes any key without a field here, such as `timeout-minutes`
- `Dispatch` gives a manual start its `inputs`, each text, a number, a yes or no, an environment or one of its `options`

`github::actions::toolchain` has the steps that install a language on the runner. `toolchain::node(&Expression::literal("27"))` also adds Corepack, for the package manager of the project. `bun`, `uv`, `dot_net` and `rust` stand beside it. None restores a cache, as a job with credentials would then run what another job had stored. Actions are pinned by commit, and the name of a step says which release that is.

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
