use core::fmt;
use core::num::NonZero;
use std::collections::{BTreeMap, BTreeSet};

use itertools::Itertools;
use serde::Serialize;
use zirbana_document::provider::Form;

use crate::account::{Accounts, Provider};
use crate::error::{VendorsError, sdk};

// --- [MODELS] --------------------------------------------------------------------------

#[derive(Debug, Clone, Default, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct Catalog {
    pub versions: BTreeSet<String>,
    pub zones: BTreeSet<String>,
    pub storage: BTreeSet<String>,
    pub high_availability: Option<bool>,
    pub replicas: Option<bool>,
    pub memory_bytes: Option<u64>,
    pub vcpus: Option<u32>,
    #[serde(skip_serializing_if = "BTreeMap::is_empty")]
    pub parameters: BTreeMap<String, Parameter>,
    pub unresolved: Vec<String>,
}

#[derive(Debug, Clone, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct Parameter {
    pub kind: Option<String>,
    pub versions: BTreeSet<String>,
    pub allowed_strings: BTreeSet<String>,
    pub allowed_integers: BTreeSet<i64>,
    pub minimum: Option<i64>,
    pub maximum: Option<i64>,
    pub restart_required: Option<bool>,
}

#[derive(Debug, Clone, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct Instance {
    pub provider: Provider,
    pub resource: String,
    pub immutable: Option<String>,
    pub version: Option<String>,
    pub size: Option<String>,
    pub region: String,
    pub zone: Option<String>,
    pub state: Option<String>,
    pub role: Role,
    pub high_availability: Option<bool>,
    pub endpoints: Vec<Endpoint>,
    pub connector: Option<String>,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize)]
#[serde(rename_all = "camelCase")]
pub enum Role {
    Primary,
    Replica,
    Unknown,
}

#[derive(Debug, Clone, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct Endpoint {
    pub host: String,
    pub port: u16,
    pub private: Option<bool>,
}

impl fmt::Display for Catalog {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str("PostgreSQL")?;
        for (name, values) in [("versions", &self.versions), ("zones", &self.zones), ("storage", &self.storage)] {
            if !values.is_empty() {
                write!(f, ", {name} [{}]", values.iter().format(", "))?;
            }
        }
        self.vcpus.iter().try_for_each(|count| write!(f, ", {count} vCPUs"))?;
        self.memory_bytes.iter().try_for_each(|bytes| write!(f, ", {bytes} bytes"))?;
        self.high_availability.iter().try_for_each(|enabled| write!(f, ", high availability {enabled}"))?;
        self.replicas.iter().try_for_each(|enabled| write!(f, ", read replicas {enabled}"))?;
        self.unresolved.iter().try_for_each(|reason| write!(f, "\n  unresolved: {reason}"))
    }
}

// --- [OPERATIONS] ----------------------------------------------------------------------

fn release(name: &str) -> Option<NonZero<u16>> { name.split(['.', '_', '-']).next()?.parse().ok() }

fn scoped(form: &Form, accounts: &Accounts) -> Option<Accounts> {
    match form {
        Form::AwsRds(_) | Form::AzurePostgres(_) | Form::GoogleCloudSql(_) | Form::DigitaloceanPostgres(_) => Some(accounts.scope(form.credential_scope())),
        Form::AwsObjectStorage(_) | Form::DigitaloceanSpaces(_) | Form::CloudflareR2 | Form::DopplerProject => None,
    }
}

pub async fn observe(form: &Form, major: Option<NonZero<u16>>, accounts: &Accounts, at: jiff::Timestamp) -> Result<Option<Catalog>, VendorsError> {
    let Some(accounts) = scoped(form, accounts) else { return Ok(None) };
    let mut catalog = match form {
        Form::AwsRds(target) => aws::read(&target.region, &target.class, major, &accounts.aws(&target.region, form).await?).await?,
        Form::AzurePostgres(target) => azure::read(&target.subscription, &target.region, &target.tier, &target.size, accounts.azure(form).await?).await?,
        Form::GoogleCloudSql(target) => google::read(&target.project, &target.region, &target.tier, major, accounts.google(form).await?).await?,
        Form::DigitaloceanPostgres(target) => digitalocean::read(&target.region, &target.size, &accounts.digitalocean(form)?, at).await?,
        Form::AwsObjectStorage(_) | Form::DigitaloceanSpaces(_) | Form::CloudflareR2 | Form::DopplerProject => return Ok(None),
    };
    match major {
        _ if catalog.versions.is_empty() => catalog.unresolved.push("No available PostgreSQL versions confirmed".to_owned()),
        Some(version) if !catalog.versions.iter().any(|listed| release(listed) == Some(version)) => catalog.unresolved.push(format!("PostgreSQL {version} is not listed for {form}")),
        _ => {}
    }
    Ok(Some(catalog))
}

pub async fn instance(form: &Form, resource: &str, accounts: &Accounts) -> Result<Option<Instance>, VendorsError> {
    let Some(accounts) = scoped(form, accounts) else { return Ok(None) };
    match form {
        Form::AwsRds(target) => aws::instance(&target.region, resource, &accounts.aws(&target.region, form).await?).await,
        Form::AzurePostgres(target) => azure::instance(target, resource, accounts.azure(form).await?).await,
        Form::GoogleCloudSql(target) => google::instance(target, resource, accounts.google(form).await?.as_ref()).await,
        Form::DigitaloceanPostgres(target) => digitalocean::instance(target, resource, &accounts.digitalocean(form)?).await,
        Form::AwsObjectStorage(_) | Form::DigitaloceanSpaces(_) | Form::CloudflareR2 | Form::DopplerProject => Ok(None),
    }
}

fn mismatch(provider: Provider, resource: &str, expected: &str) -> VendorsError { sdk(provider, "match the PostgreSQL service")(format!("{resource} does not identify PostgreSQL in {expected}")) }

// --- [COMPOSITION] ---------------------------------------------------------------------

mod aws;
mod azure;
mod digitalocean;
mod google;
