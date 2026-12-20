use serde::Serialize;
use uuid::Uuid;
use zirbana_document::dns::{AzureDnsZone, CloudflareZone, DigitaloceanZone, GoogleDnsZone, Route53Zone, Zone};
use zirbana_document::identity::ZoneId;
use zirbana_document::names::VariableName;

use crate::account::Accounts;
use crate::dns::{ChangeId, Observation, aws, azure, cloudflare, digitalocean, google, observe};
use crate::error::VendorsError;

// --- [REQUESTS] ------------------------------------------------------------------------

#[derive(Debug, Clone)]
pub enum PublicZone {
    Cloudflare(CloudflareZone),
    Digitalocean(DigitaloceanZone),
    Route53 { id: ZoneId, region: Option<String>, credential: Option<VariableName> },
    CloudDns(GoogleDnsZone),
    Azure(AzureDnsZone),
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum ZoneIntent {
    Adopt,
    Create { operation: Uuid },
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize)]
pub enum ZoneAction {
    Adopt,
    Create,
    Recover,
}

#[derive(Debug)]
pub struct ZoneReceipt {
    pub zone: Zone,
    pub action: ZoneAction,
    pub change: Option<ChangeId>,
    pub observation: Result<Observation, VendorsError>,
}

#[derive(Debug)]
pub struct ZonePlan {
    request: PublicZone,
    intent: ZoneIntent,
    action: ZoneAction,
    basis: Option<Located>,
}

#[derive(Debug, PartialEq, Eq)]
pub(super) struct Located {
    pub zone: Zone,
    pub observation: Observation,
    pub operation: Option<Uuid>,
}

// --- [LIFECYCLE] -----------------------------------------------------------------------

impl ZonePlan {
    #[must_use]
    pub const fn action(&self) -> ZoneAction { self.action }

    #[must_use]
    pub fn observation(&self) -> Option<&Observation> { self.basis.as_ref().map(|located| &located.observation) }

    pub async fn apply(&self, accounts: &Accounts) -> Result<ZoneReceipt, VendorsError> {
        let found = self.request.locate(accounts).await?;
        match (&self.intent, self.basis.as_ref(), found) {
            (ZoneIntent::Create { operation }, None, None) => match self.request.create(accounts, *operation).await {
                Err(error) if self.request.tracks_operation() && (!error.rejected() || matches!(error, VendorsError::OccupiedZone(_))) => match self.request.locate(accounts).await {
                    Ok(Some(Located { zone, observation, operation: recorded })) if recorded == Some(*operation) => {
                        Ok(ZoneReceipt { zone, action: ZoneAction::Recover, change: None, observation: Ok(observation) })
                    }
                    _ => Err(error),
                },
                result => result,
            },
            (ZoneIntent::Create { operation }, prior, Some(found))
                if found.operation == Some(*operation) && prior.is_none_or(|prior| prior.zone == found.zone && prior.observation.same_authority(&found.observation)) =>
            {
                let Located { zone, observation, .. } = found;
                Ok(ZoneReceipt { zone, action: ZoneAction::Recover, change: None, observation: Ok(observation) })
            }
            (ZoneIntent::Adopt, Some(expected), Some(found)) if expected.zone == found.zone && expected.observation.same_authority(&found.observation) => {
                let Located { zone, observation, .. } = found;
                Ok(ZoneReceipt { zone, action: ZoneAction::Adopt, change: None, observation: Ok(observation) })
            }
            _ => Err(VendorsError::AuthorityChanged),
        }
    }
}

impl PublicZone {
    pub async fn plan(&self, accounts: &Accounts, intent: ZoneIntent) -> Result<ZonePlan, VendorsError> {
        match (self, &intent) {
            (Self::Cloudflare(zone), ZoneIntent::Create { .. }) if zone.account.is_none() => Err(VendorsError::MissingZoneAccount(zone.id.clone())),
            _ => Ok(()),
        }?;
        let basis = self.locate(accounts).await?;
        let action = match (&intent, &basis) {
            (ZoneIntent::Adopt, Some(_)) => Ok(ZoneAction::Adopt),
            (ZoneIntent::Adopt, None) => Err(VendorsError::MissingZone(self.id().clone())),
            (ZoneIntent::Create { operation }, Some(found)) if found.operation == Some(*operation) => Ok(ZoneAction::Recover),
            (ZoneIntent::Create { .. }, Some(_)) => Err(VendorsError::OccupiedZone(self.id().clone())),
            (ZoneIntent::Create { .. }, None) => Ok(ZoneAction::Create),
        }?;
        Ok(ZonePlan { request: self.clone(), intent, action, basis })
    }

    const fn tracks_operation(&self) -> bool { matches!(self, Self::Route53 { .. } | Self::CloudDns(_) | Self::Azure(_)) }

    const fn id(&self) -> &ZoneId {
        match self {
            Self::Cloudflare(zone) => &zone.id,
            Self::Digitalocean(zone) => &zone.id,
            Self::Route53 { id, .. } => id,
            Self::CloudDns(zone) => &zone.id,
            Self::Azure(zone) => &zone.id,
        }
    }

    async fn locate(&self, accounts: &Accounts) -> Result<Option<Located>, VendorsError> {
        match self {
            Self::Cloudflare(zone) => cloudflare::locate(zone, accounts.scope(zone.credential.as_ref()).token(zirbana_document::provider::cloudflare::CREDENTIAL, &zone.id)?).await,
            Self::Digitalocean(zone) => digitalocean::locate(zone, accounts.scope(zone.credential.as_ref()).digitalocean(&zone.id)?).await,
            Self::Route53 { id, region, credential } => {
                let config = accounts.scope(credential.as_ref()).aws(region.as_deref().unwrap_or("us-east-1"), id).await?;
                aws::locate_aws(config, id, region.as_ref(), credential.as_ref()).await
            }
            Self::CloudDns(zone) => google::locate_google(zone, accounts.scope(zone.credential.as_ref()).google(&zone.id).await?).await,
            Self::Azure(zone) => azure::locate_azure(zone, accounts.scope(zone.credential.as_ref()).azure(&zone.id).await?).await,
        }
    }

    async fn create(&self, accounts: &Accounts, operation: Uuid) -> Result<ZoneReceipt, VendorsError> {
        let (zone, change, observation) = match self {
            Self::Cloudflare(zone) => {
                let (zone, observation) = cloudflare::create(zone, accounts.scope(zone.credential.as_ref()).token(zirbana_document::provider::cloudflare::CREDENTIAL, &zone.id)?).await?;
                (zone, None, Ok(observation))
            }
            Self::Digitalocean(zone) => {
                let zone = digitalocean::create(zone, accounts.scope(zone.credential.as_ref()).digitalocean(&zone.id)?).await?;
                let observation = observe(&zone, accounts).await;
                (zone, None, observation)
            }
            Self::Route53 { id, region, credential } => {
                let config = accounts.scope(credential.as_ref()).aws(region.as_deref().unwrap_or("us-east-1"), id).await?;
                let (zone, change, observation) = aws::create_aws(config, id, region.as_ref(), credential.as_ref(), operation).await?;
                (zone, change, Ok(observation))
            }
            Self::CloudDns(zone) => {
                let (zone, observation) = google::create_google(zone, accounts.scope(zone.credential.as_ref()).google(&zone.id).await?, operation).await?;
                (zone, None, Ok(observation))
            }
            Self::Azure(zone) => {
                let (zone, observation) = azure::create_azure(zone, accounts.scope(zone.credential.as_ref()).azure(&zone.id).await?, operation).await?;
                (zone, None, Ok(observation))
            }
        };
        Ok(ZoneReceipt { zone, action: ZoneAction::Create, change, observation })
    }
}

pub(super) fn route53_zone(id: &ZoneId, region: Option<&String>, credential: Option<&VariableName>, native: &str) -> Route53Zone {
    Route53Zone { id: id.clone(), region: region.cloned(), credential: credential.cloned(), hosted_zone: native.to_owned() }
}
