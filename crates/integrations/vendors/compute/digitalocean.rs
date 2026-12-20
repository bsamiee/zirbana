use core::fmt::Display;
use core::net::IpAddr;
use core::num::NonZero;
use std::collections::BTreeSet;

use bytesize::MIB;
use futures::future;
use itertools::{Either, Itertools};
use reqwest::StatusCode;
use rsdo::types::{
    ActionsGetResponseActionStatus, DropletActionsGetResponseActionStatus, DropletActionsPostBody, DropletActionsPostBodySubtype0, DropletActionsPostBodySubtype0Type, DropletActionsPostBodySubtype4,
    DropletActionsPostBodySubtype4Type, DropletsCreateBody, DropletsCreateResponse, DropletsGetResponseDroplet, DropletsGetResponseDropletNetworksV4ItemType, DropletsGetResponseDropletStatus,
    DropletsListType, SingleDropletRequestImage, TagsAssignResourcesBody, TagsAssignResourcesBodyResourcesItem, TagsAssignResourcesBodyResourcesItemResourceType, TagsCreateBody,
};
use serde::de::DeserializeOwned;
use serde::{Deserialize, Serialize};
use uuid::Uuid;
use zirbana_document::local::UserName;

use super::{AllocationError, DropletLaunch, Instance, PowerState, cloud_init};
use crate::account::Provider;
use crate::capacity::Hardware;
use crate::digitalocean::{account, catalog};
use crate::error::{Call, VendorsError, sdk};
use crate::http::{client, requested};

// --- [MODELS] --------------------------------------------------------------------------

#[derive(Debug)]
pub struct DropletCreate<'input> {
    pub name: &'input str,
    pub ownership: &'input str,
    pub region: &'input str,
    pub size: &'input str,
    pub image: &'input str,
    pub ssh_key: &'input str,
    pub vpc: Option<Uuid>,
    pub subnet: Option<Uuid>,
    pub ipv6: bool,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub struct ActionReceipt {
    pub id: NonZero<u64>,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ActionState {
    Pending,
    Complete,
    Expired,
    Failed,
}

// --- [OBSERVATION] ---------------------------------------------------------------------

pub async fn observe(id: &str, token: &str) -> Result<Instance, VendorsError> {
    let id = id.parse().map_err(sdk(Provider::Digitalocean, "decode the Droplet ID"))?;
    let held = read(&account(token)?, id).await?;
    held.map(instance).ok_or_else(|| VendorsError::MissingInstance { provider: Provider::Digitalocean, id: id.to_string() })
}

async fn read(http: &rsdo::Client, id: NonZero<u64>) -> Result<Option<DropletsGetResponseDroplet>, VendorsError> {
    let operation = "retrieve a Droplet";
    let error = sdk(Provider::Digitalocean, operation);
    match http.droplets_get(id).await {
        Ok(reply) => {
            let held = reply.into_inner().droplet.ok_or_else(|| error(format!("the response omitted Droplet {id}")))?;
            let actual = identity(held.id, operation)?;
            (id == actual).then_some(held).map(Some).ok_or_else(|| error(format!("requested Droplet {id}, received {actual}")))
        }
        Err(rsdo::Error::UnexpectedResponse(response)) if response.status() == StatusCode::NOT_FOUND => Ok(None),
        Err(source) => Err(sdk(Provider::Digitalocean, operation)(source)),
    }
}

fn instance(held: DropletsGetResponseDroplet) -> Instance {
    let (public, private): (Vec<_>, Vec<_>) = held.networks.v4.into_iter().filter_map(|interface| interface.type_.zip(interface.ip_address)).partition_map(|(kind, address)| match kind {
        DropletsGetResponseDropletNetworksV4ItemType::Public => Either::Left(IpAddr::V4(address)),
        DropletsGetResponseDropletNetworksV4ItemType::Private => Either::Right(IpAddr::V4(address)),
    });
    let public = public.into_iter().chain(held.networks.v6.into_iter().filter_map(|interface| interface.type_.and(interface.ip_address).map(IpAddr::V6))).unique().collect();
    Instance {
        id: held.id.to_string(),
        state: held.status.to_string(),
        power: match held.status {
            DropletsGetResponseDropletStatus::Active => PowerState::Running,
            DropletsGetResponseDropletStatus::Off => PowerState::Stopped,
            DropletsGetResponseDropletStatus::Archive => PowerState::Unknown,
            DropletsGetResponseDropletStatus::New => PowerState::Transitioning,
        },
        region: held.region.slug,
        zone: None,
        size: held.size_slug,
        hardware: Hardware {
            vcpus: u32::try_from(held.vcpus).ok().filter(|&cpus| cpus > 0),
            memory_bytes: u64::try_from(held.memory).ok().filter(|&mib| mib > 0).and_then(|mib| mib.checked_mul(MIB)),
            gpus: held.gpu_info.and_then(|gpu| gpu.count?.try_into().ok()),
            ..Hardware::default()
        },
        public,
        private: private.into_iter().unique().collect(),
    }
}

pub async fn lookup(name: &str, ownership: &str, token: &str) -> Result<Option<String>, VendorsError> {
    let operation = "find a Droplet by its ownership tag";
    let error = sdk(Provider::Digitalocean, operation);
    let http = account(token)?;
    let list = async |kind, tag| {
        catalog(async |page, per_page| {
            let response = http.droplets_list(None, Some(page), Some(per_page), tag, kind).await.map_err(sdk(Provider::Digitalocean, operation))?.into_inner();
            let next = response.links.and_then(|links| links.pages?.subtype_0?.next);
            let droplets = response.droplets.into_iter().filter(|droplet| tag.is_some() || droplet.tags.iter().any(|mark| mark == ownership)).collect();
            Ok((droplets, next))
        })
        .await
    };
    let (cpu, gpu) = future::join(list(None, Some(ownership)), list(Some(DropletsListType::Gpus), None)).await;
    let droplets = match (cpu, gpu) {
        (Ok(cpu), Ok(gpu)) => Ok(cpu.into_iter().chain(gpu)),
        (Err(cpu), Err(gpu)) => Err(error(format!("{cpu}; {gpu}"))),
        (Err(failure), _) | (_, Err(failure)) => Err(failure),
    }?;
    let identities = droplets
        .map(|droplet| {
            let id = identity(droplet.id, operation)?;
            match (droplet.name.eq_ignore_ascii_case(name), droplet.tags.iter().any(|tag| tag == ownership)) {
                (true, true) => Ok(id),
                (_, false) => Err(error(format!("Droplet {id} returned for tag `{ownership}` does not carry that tag"))),
                (false, true) => Err(error(format!("tag `{ownership}` identifies Droplet {id} named `{}`, expected `{name}`", droplet.name))),
            }
        })
        .collect::<Result<BTreeSet<_>, _>>()?;
    match (identities.first(), identities.len()) {
        (None, _) => Ok(None),
        (Some(id), 1) => Ok(Some(id.to_string())),
        (Some(_), _) => Err(error(format!("tag `{ownership}` identifies multiple Droplets ({})", identities.iter().format(", ")))),
    }
}

// --- [EXECUTION] -----------------------------------------------------------------------

pub async fn create(input: &DropletCreate<'_>, token: &str) -> Result<DropletLaunch, AllocationError> {
    let operation = "create a Droplet";
    let provider = Provider::Digitalocean;
    let DropletCreate { name, ownership, region, size, image, ssh_key, vpc, subnet, ipv6 } = *input;
    match (vpc, subnet) {
        (None, Some(subnet)) => Err(AllocationError::Rejected(sdk(provider, operation)(format!("subnet {subnet} requires its VPC ID")))),
        _ => Ok(()),
    }?;
    let image = image.parse::<i64>().map_or_else(|_| SingleDropletRequestImage::Variant0(image.to_owned()), SingleDropletRequestImage::from);
    let body = DropletsCreateBody::SingleDropletRequest {
        name: name.parse().map_err(sdk(provider, "encode a Droplet name")).map_err(AllocationError::Rejected)?,
        region: Some(region.to_owned()),
        size: size.to_owned(),
        image,
        ipv6,
        vpc_uuid: vpc.map(|id| id.to_string()),
        tags: Some(vec![ownership.to_owned()]),
        user_data: Some(cloud_init(&UserName::default(), ssh_key)),
        backup_policy: None,
        backups: false,
        monitoring: false,
        private_networking: false,
        public_networking: true,
        ssh_keys: Vec::new(),
        volumes: Vec::new(),
        with_droplet_agent: None,
    };
    let answer = match subnet {
        None => mutation(account(token).map_err(AllocationError::Rejected)?.droplets_create(&body).await, operation).await?,
        Some(subnet_uuid) => {
            #[derive(Serialize)]
            struct SubnetLaunch<'input> {
                #[serde(flatten)]
                droplet: &'input DropletsCreateBody,
                subnet_uuid: Uuid,
            }

            post("droplets", &SubnetLaunch { droplet: &body, subnet_uuid }, token).await?
        }
    };
    let unexpected = sdk(provider, operation);
    match answer {
        DropletsCreateResponse::SingleDropletResponse { droplet, links } if droplet.name.eq_ignore_ascii_case(name) => {
            let action = links.actions.into_iter().filter(|link| link.rel.as_deref() == Some("create")).filter_map(|link| link.id.and_then(positive)).unique().exactly_one().ok();
            identity(droplet.id, operation).map(|id| DropletLaunch { id: id.to_string(), action })
        }
        DropletsCreateResponse::SingleDropletResponse { droplet, .. } => Err(unexpected(format!("requested `{name}`, received Droplet {} named `{}`", droplet.id, droplet.name))),
        DropletsCreateResponse::MultipleDropletResponse { droplets, .. } => Err(unexpected(format!("requested one Droplet, received {}", droplets.iter().map(|droplet| droplet.id).format(", ")))),
    }
    .map_err(AllocationError::Unconfirmed)
}

pub async fn adopted(id: NonZero<u64>, ownership: &str, token: &str) -> Result<bool, VendorsError> {
    match read(&account(token)?, id).await? {
        Some(held) => adoption(&held, ownership),
        None => Ok(false),
    }
}

pub async fn adopt(id: NonZero<u64>, ownership: &str, token: &str) -> Result<(), AllocationError> {
    let http = account(token).map_err(AllocationError::Rejected)?;
    let held =
        read(&http, id).await.map_err(AllocationError::Rejected)?.ok_or_else(|| AllocationError::Rejected(sdk(Provider::Digitalocean, "adopt the Droplet")(format!("Droplet {id} does not exist"))))?;
    match adoption(&held, ownership).map_err(AllocationError::Rejected)? {
        true => Ok(()),
        false => assign_tag(&http, ownership, TagsAssignResourcesBodyResourcesItemResourceType::Droplet, id.to_string()).await,
    }
}

async fn assign_tag(http: &rsdo::Client, ownership: &str, resource_type: TagsAssignResourcesBodyResourcesItemResourceType, id: String) -> Result<(), AllocationError> {
    let get = ownership.parse().map_err(sdk(Provider::Digitalocean, "encode the allocation tag")).map_err(AllocationError::Rejected)?;
    match http.tags_get(&get).await {
        Err(rsdo::Error::UnexpectedResponse(answer)) if answer.status() == StatusCode::NOT_FOUND => {
            let name = ownership.parse().map_err(sdk(Provider::Digitalocean, "encode the new allocation tag")).map_err(AllocationError::Rejected)?;
            mutation(http.tags_create(&TagsCreateBody { name: Some(name), resources: None }).await, "create the allocation tag").await.map(|_| ())
        }
        answer => mutation(answer, "find the allocation tag").await.map(|_| ()),
    }?;
    let tag = ownership.parse().map_err(sdk(Provider::Digitalocean, "encode the allocation tag assignment")).map_err(AllocationError::Rejected)?;
    let body = TagsAssignResourcesBody { resources: vec![TagsAssignResourcesBodyResourcesItem { resource_id: Some(id), resource_type: Some(resource_type) }] };
    mutation(http.tags_assign_resources(&tag, &body).await, "assign the allocation tag").await
}

pub async fn execute(id: NonZero<u64>, body: &DropletActionsPostBody, ownership: &str, token: &str) -> Result<ActionReceipt, AllocationError> {
    let http = account(token).map_err(AllocationError::Rejected)?;
    let operation = "start a Droplet action";
    let held = read(&http, id).await.map_err(AllocationError::Rejected)?.ok_or_else(|| AllocationError::Rejected(sdk(Provider::Digitalocean, operation)(format!("Droplet {id} does not exist"))))?;
    owns(&held, ownership).map_err(AllocationError::Rejected)?;
    let answer = mutation(http.droplet_actions_post(id, body).await, operation).await?;
    receipt(answer.action.and_then(|action| action.id), operation)
}

pub async fn resize(id: NonZero<u64>, size: &str, disk: bool, ownership: &str, token: &str) -> Result<ActionReceipt, AllocationError> {
    execute(
        id,
        &DropletActionsPostBody {
            subtype_4: Some(DropletActionsPostBodySubtype4 { disk: Some(disk), size: Some(size.to_owned()), type_: DropletActionsPostBodySubtype4Type::Resize }),
            ..DropletActionsPostBody::default()
        },
        ownership,
        token,
    )
    .await
}

pub async fn power(id: NonZero<u64>, running: bool, ownership: &str, token: &str) -> Result<ActionReceipt, AllocationError> {
    let type_ = match running {
        true => DropletActionsPostBodySubtype0Type::PowerOn,
        false => DropletActionsPostBodySubtype0Type::Shutdown,
    };
    execute(id, &DropletActionsPostBody { subtype_0: Some(DropletActionsPostBodySubtype0 { type_ }), ..Default::default() }, ownership, token).await
}

pub async fn retired(id: NonZero<u64>, token: &str) -> Result<bool, VendorsError> { read(&account(token)?, id).await.map(|held| held.is_none()) }

pub async fn remove(id: NonZero<u64>, ownership: &str, token: &str) -> Result<(), AllocationError> {
    let http = account(token).map_err(AllocationError::Rejected)?;
    match read(&http, id).await.map_err(AllocationError::Rejected)? {
        None => Ok(()),
        Some(held) => {
            owns(&held, ownership).map_err(AllocationError::Rejected)?;
            mutation(http.droplets_destroy(id).await, "remove the Droplet").await
        }
    }
}

pub async fn action(receipt: ActionReceipt, token: &str) -> Result<ActionState, VendorsError> {
    let provider = Provider::Digitalocean;
    let operation = "observe the action";
    let id = receipt.id;
    let answer = match account(token)?.actions_get(id).await {
        Ok(answer) => answer.into_inner(),
        Err(rsdo::Error::UnexpectedResponse(response)) if response.status() == StatusCode::NOT_FOUND => return Ok(ActionState::Expired),
        Err(error) => return Err(sdk(provider, operation)(error)),
    };
    let found = answer.action.filter(|action| action.id.and_then(positive) == Some(id)).ok_or_else(|| sdk(provider, operation)(format!("the response omitted action {id}")))?;
    Ok(match found.status {
        ActionsGetResponseActionStatus::InProgress => ActionState::Pending,
        ActionsGetResponseActionStatus::Completed => ActionState::Complete,
        ActionsGetResponseActionStatus::Errored => ActionState::Failed,
    })
}

pub(super) async fn launch(id: &str, action: NonZero<u64>, token: &str) -> Result<bool, VendorsError> {
    let operation = "read the Droplet create action";
    let provider = Provider::Digitalocean;
    let id = id.parse::<NonZero<u64>>().map_err(sdk(provider, operation))?;
    let answer = account(token)?.droplet_actions_get(id, action).await.map_err(sdk(provider, operation))?.into_inner();
    let received = answer
        .action
        .filter(|received| {
            received.id.and_then(positive) == Some(action)
                && received.resource_id.is_none_or(|resource| positive(resource) == Some(id))
                && received.type_.as_deref().is_none_or(|kind| kind == "create")
        })
        .ok_or_else(|| sdk(provider, operation)(format!("Droplet {id} did not report action {action}")))?;
    match received.status {
        DropletActionsGetResponseActionStatus::InProgress => Ok(false),
        DropletActionsGetResponseActionStatus::Completed => Ok(true),
        DropletActionsGetResponseActionStatus::Errored => Err(sdk(provider, operation)(format!("Droplet {id} creation failed in action {action}"))),
    }
}

fn adoption(droplet: &DropletsGetResponseDroplet, identity: &str) -> Result<bool, VendorsError> { tagged(&droplet.tags, identity, format_args!("Droplet {}", droplet.id)) }

fn tagged(tags: &[String], identity: &str, subject: impl Display) -> Result<bool, VendorsError> {
    let namespace = identity.split_once(':').map(|(prefix, _)| prefix);
    match tags.iter().find(|tag| tag.as_str() != identity && tag.split_once(':').is_some_and(|(other, _)| Some(other) == namespace)) {
        Some(other) => Err(sdk(Provider::Digitalocean, "match the allocation tag")(format!("{subject} already belongs to {other}"))),
        None => Ok(tags.iter().any(|tag| tag == identity)),
    }
}

fn owns(droplet: &DropletsGetResponseDroplet, ownership: &str) -> Result<(), VendorsError> {
    adoption(droplet, ownership)?.then_some(()).ok_or_else(|| sdk(Provider::Digitalocean, "match the Droplet owner")(format!("Droplet {} does not carry tag {ownership}", droplet.id)))
}

fn positive(id: i64) -> Option<NonZero<u64>> { u64::try_from(id).ok().and_then(NonZero::new) }

fn identity(id: i64, operation: &'static str) -> Result<NonZero<u64>, VendorsError> {
    positive(id).ok_or_else(|| sdk(Provider::Digitalocean, operation)(format!("DigitalOcean returned invalid Droplet ID {id}")))
}

fn receipt(id: Option<i64>, operation: &'static str) -> Result<ActionReceipt, AllocationError> {
    id.and_then(positive).map(|id| ActionReceipt { id }).ok_or_else(|| AllocationError::Unconfirmed(sdk(Provider::Digitalocean, operation)("the response omitted a valid action ID")))
}

async fn mutation<T>(result: Result<rsdo::ResponseValue<T>, rsdo::Error<()>>, operation: &'static str) -> Result<T, AllocationError> {
    let provider = Provider::Digitalocean;
    match result {
        Ok(answer) => Ok(answer.into_inner()),
        Err(rsdo::Error::UnexpectedResponse(response)) => {
            let status = response.status();
            let call = Call::request(provider, response.url());
            let body = response.text().await.unwrap_or_else(|error| error.to_string());
            Err(outcome(VendorsError::Answered { call, status, body }))
        }
        Err(error @ rsdo::Error::InvalidRequest(_)) => Err(AllocationError::Rejected(sdk(provider, operation)(error))),
        Err(error) => Err(AllocationError::Unconfirmed(sdk(provider, operation)(error))),
    }
}

fn outcome(error: VendorsError) -> AllocationError {
    match error {
        VendorsError::Answered {
            status:
                StatusCode::BAD_REQUEST
                | StatusCode::UNAUTHORIZED
                | StatusCode::PAYMENT_REQUIRED
                | StatusCode::FORBIDDEN
                | StatusCode::NOT_FOUND
                | StatusCode::UNPROCESSABLE_ENTITY
                | StatusCode::TOO_MANY_REQUESTS,
            ..
        }
        | VendorsError::Sdk { operation: "build API request", .. } => AllocationError::Rejected(error),
        _ => AllocationError::Unconfirmed(error),
    }
}

async fn post<T: DeserializeOwned>(path: &str, body: &impl Serialize, token: &str) -> Result<T, AllocationError> {
    let http = client().map_err(AllocationError::Rejected)?;
    requested(Provider::Digitalocean, http.post(format!("https://api.digitalocean.com/v2/{path}")).bearer_auth(token).json(body)).await.map_err(outcome)
}

// --- [COMPOSITION] ---------------------------------------------------------------------

pub mod storage;
