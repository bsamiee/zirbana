use core::fmt;
use core::num::NonZero;
use std::collections::BTreeSet;

use itertools::Itertools;
use serde::Serialize;
use zirbana_document::provider::Form;

use crate::account::Accounts;
use crate::error::VendorsError;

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
    pub unresolved: Vec<String>,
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

fn release(name: &str) -> Option<NonZero<u16>> { name.split('.').next()?.parse().ok() }

pub async fn observe(form: &Form, major: Option<NonZero<u16>>, accounts: &Accounts<'_>) -> Result<Option<Catalog>, VendorsError> {
    let accounts = accounts.scope(form.credential_scope());
    let mut catalog = match form {
        Form::AwsRds(target) => aws::read(&target.region, &target.class, major, &accounts.aws(&target.region, form).await?).await?,
        Form::AzurePostgres(target) => azure::read(&target.subscription, &target.region, &target.tier, &target.size, accounts.azure(form).await?).await?,
        Form::GoogleCloudSql(target) => google::read(&target.project, &target.region, &target.tier, accounts.google(form).await?).await?,
        Form::DigitaloceanPostgres(target) => digitalocean::read(&target.region, &target.size, &accounts.digitalocean(form)?).await?,
        Form::AwsObjectStorage(_) | Form::DigitaloceanSpaces(_) | Form::CloudflareR2 | Form::DopplerProject => return Ok(None),
    };
    match major {
        _ if catalog.versions.is_empty() => catalog.unresolved.push("No available PostgreSQL versions confirmed".to_owned()),
        Some(version) if !catalog.versions.iter().any(|listed| release(listed) == Some(version)) => catalog.unresolved.push(format!("PostgreSQL {version} is not listed for {form}")),
        _ => {}
    }
    Ok(Some(catalog))
}

// --- [COMPOSITION] ---------------------------------------------------------------------

pub mod aws;
pub mod azure;
pub mod digitalocean;
pub mod google;
