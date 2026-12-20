use core::num::NonZero;
use core::ops::Range;
use std::collections::BTreeMap;
use std::io;

use futures::future::OptionFuture;
use futures::{StreamExt, stream};
use jiff::Timestamp;
use jiff::civil::Date;
use serde::Serialize;
use serde_with::{DisplayFromStr, serde_as};
use zirbana_document::definition::Document;
use zirbana_document::machine::Server;
use zirbana_document::names::Name;
use zirbana_vendors::billing::{Bill, Scope};
use zirbana_vendors::capacity::{Offering, observe};
use zirbana_vendors::account::Accounts;
use zirbana_vendors::error::VendorsError;

use super::Error;
use crate::host::Host;
use crate::inventory::access_inputs;
use crate::error::DeploymentError;
use crate::plan::Target;

#[derive(Debug, Serialize)]
pub struct Report<'a> {
    pub at: Timestamp,
    pub backend: &'a Name,
    pub environment: &'a Name,
    pub quotes: Vec<Quote<'a>>,
    pub existing_machines: Vec<&'a Name>,
    pub billing: Option<Billing<'a>>,
}

#[serde_as]
#[derive(Debug, Serialize)]
pub struct Quote<'a> {
    pub machines: Vec<&'a Name>,
    #[serde_as(serialize_as = "Result<_, DisplayFromStr>")]
    pub evidence: Result<Option<Offering>, VendorsError>,
}

#[derive(Debug, Serialize)]
pub struct Billing<'a> {
    pub dates: Range<Date>,
    pub accounts: Vec<Account<'a>>,
    pub unsupported: Vec<&'a Name>,
}

#[serde_as]
#[derive(Debug, Serialize)]
pub struct Account<'a> {
    pub scope: Scope<'a>,
    pub environment_machines: Vec<&'a Name>,
    #[serde_as(serialize_as = "Result<_, DisplayFromStr>")]
    pub evidence: Result<Bill, VendorsError>,
}

pub async fn read<'a>(document: &'a Document, target: &Target, host: &Host, parallel: NonZero<usize>, billed: Option<Range<Date>>) -> Result<Report<'a>, DeploymentError> {
    let environment = target.environment(document)?.ok_or_else(|| io::Error::new(io::ErrorKind::InvalidInput, Error::Environment))?;
    billed.as_ref().filter(|dates| dates.is_empty()).map_or(Ok(()), |_| Err(io::Error::new(io::ErrorKind::InvalidInput, "The first billing date must precede the exclusive end date")))?;
    let (held, native) = access_inputs(document, environment, host).await;
    let accounts = Accounts::new(&held.names, native);
    let mut existing_machines = Vec::new();
    let mut catalog = BTreeMap::<_, Vec<_>>::new();
    environment.machines.iter().for_each(|machine| match machine.server {
        Some(Server::Existing { .. }) => existing_machines.push(machine.id.name()),
        _ => catalog.entry(&machine.capacity).or_default().push(machine.id.name()),
    });
    let quotes = stream::iter(catalog).map(async |(capacity, machines)| Quote { machines, evidence: observe(capacity, &accounts).await }).buffered(parallel.get()).collect();
    let billing = OptionFuture::from(billed.map(async |dates| {
        let mut requested = BTreeMap::<_, Vec<_>>::new();
        let mut unsupported = Vec::new();
        let machines = environment.machines.iter().map(|machine| (machine.id.name(), &machine.capacity));
        let retiring = environment.retire_machines.iter().map(|retired| (retired.machine.name(), &retired.capacity));
        machines.chain(retiring).for_each(|(name, capacity)| match Scope::of(capacity) {
            Some(scope) => requested.entry(scope).or_default().push(name),
            None => unsupported.push(name),
        });
        let accounts = stream::iter(requested)
            .map(async |(scope, mut environment_machines)| {
                environment_machines.sort_unstable();
                environment_machines.dedup();
                Account { scope, environment_machines, evidence: scope.read(&accounts, dates.clone()).await }
            })
            .buffered(parallel.get())
            .collect()
            .await;
        Billing { dates, accounts, unsupported }
    }));
    let (quotes, billing) = tokio::join!(quotes, billing);
    Ok(Report { at: Timestamp::now(), backend: &document.backend, environment: environment.id.name(), quotes, existing_machines, billing })
}
