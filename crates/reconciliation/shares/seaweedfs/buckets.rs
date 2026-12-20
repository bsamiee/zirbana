use aws_sdk_s3::Client;
use aws_sdk_s3::error::ProvideErrorMetadata;
use aws_sdk_s3::operation::get_bucket_lifecycle_configuration::GetBucketLifecycleConfigurationOutput;
use aws_sdk_s3::types::{BucketLifecycleConfiguration, ExpirationStatus, LifecycleExpiration, LifecycleRule, LifecycleRuleFilter};
use serde_json::{Value, json};
use validated::Validated;
use zirbana_document::measure::Days;

use super::{Action, BucketPolicy};
use crate::error::{Call, ShareFailure};

// --- [MODELS] --------------------------------------------------------------------------

#[derive(Debug, Clone, Default)]
pub struct Configuration {
    pub policy: Option<Value>,
    pub lifecycle: Option<GetBucketLifecycleConfigurationOutput>,
}

// --- [OPERATIONS] ----------------------------------------------------------------------

impl Configuration {
    pub(super) async fn read(client: &Client, bucket: &str) -> Validated<Option<Self>, ShareFailure> {
        match client.head_bucket().bucket(bucket).send().await {
            Ok(_) => (),
            Err(error) if error.as_service_error().is_some_and(|service| service.is_not_found() || ProvideErrorMetadata::code(service) == Some("NoSuchBucket")) => return Validated::Good(None),
            Err(source) => return Validated::from(Err(failed(bucket, "HeadBucket")(source.into()))),
        }
        let (policy, lifecycle) = futures::future::join(client.get_bucket_policy().bucket(bucket).send(), client.get_bucket_lifecycle_configuration().bucket(bucket).send()).await;
        let lifecycle = match lifecycle {
            Ok(output) => Ok(Some(output)),
            Err(error) if error.as_service_error().and_then(ProvideErrorMetadata::code) == Some("NoSuchLifecycleConfiguration") => Ok(None),
            Err(source) => Err(failed(bucket, "GetBucketLifecycleConfiguration")(source.into())),
        };
        let policy = match policy {
            Ok(output) => {
                let call = || call(bucket, "GetBucketPolicy");
                output
                    .policy
                    .ok_or_else(|| ShareFailure::Incomplete { call: call(), field: "Policy" })
                    .and_then(|text| zirbana_document::wire::read(text.as_bytes()).map(Some).map_err(|source| ShareFailure::Undecoded { call: call(), source }))
            }
            Err(error) if error.as_service_error().and_then(ProvideErrorMetadata::code) == Some("NoSuchBucketPolicy") => Ok(None),
            Err(source) => Err(failed(bucket, "GetBucketPolicy")(source.into())),
        };
        Validated::from(policy).map2(Validated::from(lifecycle), |policy, lifecycle| Some(Self { policy, lifecycle }))
    }

    pub(super) fn changes(&self, bucket: &str, policy: Option<BucketPolicy>) -> Validated<Vec<Action>, ShareFailure> {
        Validated::from(self.public(bucket, policy.map(|wanted| wanted.public)))
            .map2(Validated::from(self.expiry(bucket, policy.and_then(|wanted| wanted.expire))), |public, lifecycle| public.into_iter().chain(lifecycle).collect())
    }

    fn public(&self, bucket: &str, public: Option<bool>) -> Result<Option<Action>, ShareFailure> {
        const SID: &str = "ZirbanaPublicRead";
        let mut document = self.policy.clone().unwrap_or_else(|| json!({ "Version": "2012-10-17", "Statement": [] }));
        let unreported = || ShareFailure::Incomplete { call: call(bucket, "GetBucketPolicy"), field: "Statement" };
        let field = document.get_mut("Statement").ok_or_else(unreported)?;
        let statements = match field.take() {
            Value::Array(statements) => Ok(statements),
            statement @ Value::Object(_) => Ok(vec![statement]),
            _ => Err(unreported()),
        }?;
        let owned = |statement: &Value| statement.get("Sid").and_then(Value::as_str) == Some(SID);
        let anonymous = |statement: &Value| {
            let wildcard = |value: &Value| value.as_str() == Some("*") || value.as_array().is_some_and(|values| values.iter().any(|item| item.as_str() == Some("*")));
            statement.get("NotPrincipal").is_some()
                || statement.get("Principal").is_some_and(|principal| wildcard(principal) || principal.as_object().is_some_and(|types| types.values().any(wildcard)))
        };
        match public {
            Some(public) if statements.iter().any(|statement| !owned(statement) && anonymous(statement) && (public || statement.get("Effect").and_then(Value::as_str) != Some("Deny"))) =>
                return Err(ShareFailure::PublicPolicy { bucket: bucket.to_owned() }),
            _ => (),
        }
        let wanted = (public == Some(true)).then(|| {
            json!({
                "Sid": SID, "Effect": "Allow", "Principal": "*", "Action": "s3:GetObject", "Resource": format!("arn:aws:s3:::{bucket}/*")
            })
        });
        let held = statements.iter().filter(|statement| owned(statement));
        if held.eq(wanted.iter()) {
            return Ok(None);
        }
        let updated = statements.into_iter().filter(|statement| !owned(statement)).chain(wanted).collect::<Vec<_>>();
        let bucket = bucket.to_owned();
        Ok(Some(match updated.as_slice() {
            [] => Action::DeleteBucketPolicy { bucket },
            _ => {
                *field = Value::Array(updated);
                Action::PutBucketPolicy { bucket, policy: document }
            }
        }))
    }

    fn expiry(&self, bucket: &str, days: Option<Days>) -> Result<Option<Action>, ShareFailure> {
        const ID: &str = "zirbana-expire";
        let build = |source| ShareFailure::S3Input { call: call(bucket, "PutBucketLifecycleConfiguration"), source };
        let wanted = days
            .map(|days| {
                let count = i32::try_from(days.0.get()).map_err(|_| ShareFailure::Expiry { bucket: bucket.to_owned(), days })?;
                LifecycleRule::builder()
                    .id(ID)
                    .status(ExpirationStatus::Enabled)
                    .filter(LifecycleRuleFilter::builder().prefix("").build())
                    .expiration(LifecycleExpiration::builder().days(count).build())
                    .build()
                    .map_err(build)
            })
            .transpose()?;
        let owned = |rule: &&LifecycleRule| rule.id() == Some(ID);
        let observed = self.lifecycle.as_ref().map_or(&[][..], GetBucketLifecycleConfigurationOutput::rules);
        let same = |actual: &LifecycleRule, expected: &LifecycleRule| {
            actual == expected
                || (actual.filter == Some(LifecycleRuleFilter::builder().build()) && {
                    let mut normalized = actual.clone();
                    normalized.filter.clone_from(&expected.filter);
                    &normalized == expected
                })
        };
        let mut held = observed.iter().filter(owned);
        let unchanged = match (held.next(), held.next(), &wanted) {
            (None, _, None) => true,
            (Some(actual), None, Some(expected)) => same(actual, expected),
            _ => false,
        };
        (!unchanged)
            .then(|| {
                let rules = observed.iter().filter(|rule| !owned(rule)).cloned().chain(wanted).collect::<Vec<_>>();
                match rules.as_slice() {
                    [] => Ok(Action::DeleteBucketLifecycle { bucket: bucket.to_owned() }),
                    _ => {
                        let lifecycle = BucketLifecycleConfiguration::builder().set_rules(Some(rules)).build().map_err(build)?;
                        let minimum = self.lifecycle.as_ref().and_then(|configuration| configuration.transition_default_minimum_object_size.clone());
                        Ok(Action::PutBucketLifecycleConfiguration { bucket: bucket.to_owned(), lifecycle, minimum })
                    }
                }
            })
            .transpose()
    }
}

fn call(bucket: &str, action: &'static str) -> Call { Call::Seaweedfs { action, share: bucket.to_owned() } }

pub(super) fn failed(bucket: &str, action: &'static str) -> impl FnOnce(aws_sdk_s3::Error) -> ShareFailure {
    let call = call(bucket, action);
    move |source| ShareFailure::S3 { call, source: Box::new(source) }
}
