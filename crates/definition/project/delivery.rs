use core::{num::NonZero, str::FromStr};
use std::sync::LazyLock;

use croner::parser::CronParser;
use itertools::Itertools;
use jiff::{Timestamp, ZonedDateTime, tz::TimeZone};
use regex::Regex;
use schemars::JsonSchema;
use serde_with::{DeserializeFromStr, SerializeDisplay};

use crate::errors::InvalidValue;
use crate::names::{pattern, text};
use crate::quantities::Duration;
use crate::reference::{Id, Kind};
use crate::schema::{builder, record};
use crate::secrets::Source;

// --- [TYPES] ---------------------------------------------------------------------------

// --- [DELIVERY]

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
            .chain(self.preview_data())
    }

    pub(crate) fn preview_data(&self) -> Option<(&Id<{ Kind::Environment }>, &'static [&'static str])> {
        let Self::GitHub(github) = self;
        Some((github.preview.as_ref()?.data.as_ref()?, ["github.delivery", "preview", "data"].as_slice()))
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
    #[schemars(description = "Engine release to install. By default, install the release of the engine that generated the workflow.")]
    pub engine: Option<EngineRelease> = None,
}

#[derive(Debug, Clone, PartialEq, Eq, DeserializeFromStr, SerializeDisplay, JsonSchema, derive_more::Display, crate::Rewrite)]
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
            .ok_or_else(|| InvalidValue::withheld("a GitHub repository such as `acme/shop`, with no login or token"))?;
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
    #[schemars(description = "Environment whose newest sanitized archive a new preview starts from. Omit to start with the schema and seeds.")]
    pub data: Option<Id<{ Kind::Environment }>> = None,
    #[schemars(description = "Run the schedules of processes and queues in previews that start from `data`. Defaults to `false`, so no preview repeats what the original does by the clock.")]
    pub schedules: bool = false,
    #[schemars(description = "Application secret source for previews. Keys are scoped to each preview's environment name.")]
    pub application_secrets: Option<Source> = None,
}

#[record]
#[schemars(rename = "github.EngineRelease")]
pub struct EngineRelease {
    #[schemars(description = "GitHub repository that publishes the engine release.")]
    pub repository: Repository,
    #[schemars(description = "Exact engine version, without the release tag's `v` prefix.")]
    pub version: ReleaseVersion,
    #[schemars(description = "GitHub Actions run ID with the private installation artifact. Omit to download the tagged release assets.")]
    pub run: Option<NonZero<u64>> = None,
}

text! {
    Branch(named "a Git branch name such as `main` or `release/1.2`, without `refs/heads/`")
        where |branch: &str| !branch.starts_with('-') && !branch.starts_with("refs/heads/") && gix_validate::reference::branch_name(format!("refs/heads/{branch}").as_str().into()).is_ok();
    Runner(named "the label of a GitHub Actions runner such as `ubuntu-latest`") where |label: &str| !label.is_empty() && label.trim() == label;
    ReleaseVersion(named "an exact engine version such as `1.2.3` or `1.2.3-alpha.1`") where |version: &str| semver::Version::parse(version).is_ok();
}

crate::Rewrite! { Branch, Runner, ReleaseVersion }

// --- [SCHEDULES]

#[derive(Debug, Clone, PartialEq, Eq, DeserializeFromStr, SerializeDisplay, JsonSchema, derive_more::AsRef, derive_more::Display, crate::Rewrite)]
#[schemars(with = "String", rename = "github.Cron", description = "Cron expression of GitHub Actions in UTC: minute, hour, day, month and weekday, such as `30 5 * * MON-FRI`.")]
#[as_ref(str)]
pub struct CronExpression(String);

impl FromStr for CronExpression {
    type Err = InvalidValue;

    fn from_str(text: &str) -> Result<Self, Self::Err> {
        static GRAMMAR: LazyLock<Regex> = LazyLock::new(|| {
            let fields = ["[0-5]?[0-9]", "[01]?[0-9]|2[0-3]", "[0-2]?[0-9]|3[01]", "0?[1-9]|1[0-2]|[A-Za-z]{3}", "0?[0-6]|[A-Za-z]{3}"].map(|value| {
                let entry = format!(r"(?:\*|(?:{value})(?:-(?:{value}))?)(?:/(?:{value}))?");
                format!("{entry}(?:,{entry})*")
            });
            pattern(&fields.join(" "))
        });
        let written = text.split_ascii_whitespace().join(" ");
        let schedule = GRAMMAR.is_match(&written).then(|| written.to_ascii_uppercase().replace("SUN", "0"));
        let parsed = schedule.and_then(|stated| CronParser::builder().sloppy_ranges(true).build().parse(&stated).ok());
        let occurs = parsed.is_some_and(|cron| cron.find_next_occurrence(&ZonedDateTime::new(Timestamp::UNIX_EPOCH, TimeZone::UTC), false).is_ok());
        occurs
            .then_some(Self(written))
            .ok_or_else(|| InvalidValue::new("a cron expression such as `30 5 * * MON-FRI`: minute, hour, day, month and weekday from `0` or `SUN` to `6` or `SAT`, on a date that exists", text))
    }
}
