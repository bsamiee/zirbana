use core::str::FromStr;

use schemars::JsonSchema;
use serde_with::{DeserializeFromStr, SerializeDisplay};

use crate::app::process::CronExpression;
use crate::errors::InvalidValue;
use crate::names::text;
use crate::quantities::Duration;
use crate::reference::{Id, Kind};
use crate::schema::{builder, record};

// --- [TYPES] ---------------------------------------------------------------------------

#[record(derive_more::From)]
pub enum Delivery {
    #[serde(rename = "github.delivery")]
    #[schemars(transform = builder(&["production"]))]
    GitHub(GitHub),
}

impl Delivery {
    pub(crate) fn targets(&self) -> impl Iterator<Item = (&Id<{ Kind::Environment }>, &'static [&'static str])> {
        let Self::GitHub(github) = self;
        core::iter::once((&github.production, ["github.delivery", "production"].as_slice()))
            .chain(github.preview.as_ref().map(|policy| (&policy.environment, ["github.delivery", "preview", "environment"].as_slice())))
    }
}

#[record]
#[schemars(rename = "github.Delivery", description = "GitHub delivery settings. By default, use the Git repository's origin and default branch.")]
pub struct GitHub {
    #[schemars(description = "Environment deployed when a revision reaches the production branch.")]
    pub production: Id<{ Kind::Environment }>,
    #[schemars(description = "Repository owned by the named GitHub user or organization.")]
    pub repository: Option<Repository> = None,
    #[schemars(description = "Production branch, using the repository's default when omitted.")]
    pub branch: Option<Branch> = None,
    #[schemars(description = "Preview deployments for open pull requests and their expiration policy.")]
    pub preview: Option<PreviewPolicy> = None,
    #[schemars(description = "Cron schedule for GitHub Actions to inspect drift and expire previews.")]
    pub drift: Option<CronExpression> = None,
    #[schemars(description = "GitHub Actions runner label for the workflow.")]
    pub runner: Option<Runner> = None,
}

#[derive(Debug, Clone, PartialEq, Eq, DeserializeFromStr, SerializeDisplay, JsonSchema, derive_more::Display)]
#[schemars(with = "String", rename = "github.Repository", description = "GitHub repository as `<owner>/<name>`.")]
#[display("{owner}/{name}")]
pub struct Repository {
    pub owner: String,
    pub name: String,
}

impl FromStr for Repository {
    type Err = InvalidValue;

    fn from_str(value: &str) -> Result<Self, Self::Err> {
        let spelled = |name: &&str| !matches!(*name, "" | "." | ".." | ".git") && name.bytes().all(|byte| byte.is_ascii_alphanumeric() || matches!(byte, b'.' | b'-' | b'_'));
        let (owner, name) = value
            .strip_suffix(".git")
            .unwrap_or(value)
            .split_once('/')
            .filter(|(owner, name)| [owner, name].into_iter().all(spelled))
            .ok_or_else(|| match value.contains('@') {
                true => InvalidValue::withheld("a GitHub repository such as `acme/shop`, with no login or token"),
                false => InvalidValue::new("a GitHub repository such as `acme/shop`", value),
            })?;
        Ok(Self { owner: owner.to_owned(), name: name.to_owned() })
    }
}

#[record]
#[schemars(rename = "github.PreviewPolicy")]
pub struct PreviewPolicy {
    #[schemars(description = "Named environment to use as the preview template.")]
    pub environment: Id<{ Kind::Environment }>,
    #[schemars(description = "Maximum lifetime from pull request creation.")]
    pub lifetime: Duration,
}

text! {
    Branch("a Git branch name such as `main` or `release/1.2`, without `refs/heads/`")
        where |branch: &str| !branch.starts_with('-') && !branch.starts_with("refs/heads/") && gix_validate::reference::branch_name(format!("refs/heads/{branch}").as_str().into()).is_ok();
    Runner("the label of a GitHub Actions runner such as `ubuntu-latest`") where |label: &str| !label.is_empty() && label.trim() == label;
}
