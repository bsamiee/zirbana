use core::net::IpAddr;
use core::num::NonZero;
use std::collections::BTreeSet;

use bytesize::MIB;
use futures::future;
use itertools::{Either, Itertools};
use reqwest::StatusCode;
use rsdo::types::{
    DropletActionsGetResponseActionStatus, DropletsCreateBody, DropletsCreateResponse, DropletsGetResponseDroplet, DropletsGetResponseDropletNetworksV4ItemType, DropletsGetResponseDropletStatus,
    DropletsListType, SingleDropletRequestImage,
};
use serde::Serialize;
use zirbana_document::UserName;

use super::{DropletLaunch, DropletLaunchError, Instance};
use crate::capacity::Hardware;
use crate::digitalocean::{account, catalog};
use crate::{Call, Provider, VendorsError, sdk};

// --- [OPERATIONS] ----------------------------------------------------------------------

pub(super) async fn observe(id: &str, token: &str) -> Result<Instance, VendorsError> { read(id, token).await.map(instance) }

pub(super) async fn launched(id: &str, token: &str) -> Result<Instance, VendorsError> {
    let held = read(id, token).await?;
    match held.status {
        DropletsGetResponseDropletStatus::New | DropletsGetResponseDropletStatus::Active => Ok(instance(held)),
        DropletsGetResponseDropletStatus::Off | DropletsGetResponseDropletStatus::Archive => Err(sdk(Provider::Digitalocean, "launch the Droplet")(format!("Droplet {id} is {}", held.status))),
    }
}

async fn read(id: &str, token: &str) -> Result<DropletsGetResponseDroplet, VendorsError> {
    let operation = "retrieve a Droplet";
    let id = id.parse::<NonZero<u64>>().map_err(sdk(Provider::Digitalocean, operation))?;
    let error = sdk(Provider::Digitalocean, operation);
    let reply = account(token)?.droplets_get(id).await.map_err(sdk(Provider::Digitalocean, operation))?.into_inner();
    let held = reply.droplet.ok_or_else(|| error(format!("the response omitted Droplet {id}")))?;
    let actual = identity(held.id, operation)?;
    (id == actual).then_some(()).ok_or_else(|| error(format!("requested Droplet {id}, received {actual}")))?;
    Ok(held)
}

fn instance(held: DropletsGetResponseDroplet) -> Instance {
    let (public, private): (Vec<_>, Vec<_>) = held.networks.v4.into_iter().filter_map(|interface| interface.type_.zip(interface.ip_address)).partition_map(|(kind, address)| match kind {
        DropletsGetResponseDropletNetworksV4ItemType::Public => Either::Left(IpAddr::V4(address)),
        DropletsGetResponseDropletNetworksV4ItemType::Private => Either::Right(IpAddr::V4(address)),
    });
    let public = public.into_iter().chain(held.networks.v6.into_iter().filter_map(|interface| interface.ip_address.map(IpAddr::V6))).unique().collect();
    Instance {
        id: held.id.to_string(),
        state: held.status.to_string(),
        running: held.status == DropletsGetResponseDropletStatus::Active,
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

pub(super) async fn lookup(name: &str, ownership: &str, token: &str) -> Result<Option<String>, VendorsError> {
    let operation = "find a Droplet by its ownership tag";
    let error = sdk(Provider::Digitalocean, operation);
    let client = account(token)?;
    let list = async |kind, tag| {
        catalog(async |page, per_page| {
            let response = client.droplets_list(None, Some(page), Some(per_page), tag, kind).await.map_err(sdk(Provider::Digitalocean, operation))?.into_inner();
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

pub(super) async fn create(
    name: &str,
    ownership: &str,
    (region, size, image): (&str, &str, &str),
    (ssh_key, vpc, ipv6): (&str, Option<&str>, bool),
    token: &str,
) -> Result<DropletLaunch, DropletLaunchError> {
    #[derive(Serialize)]
    struct CloudConfig<'key> {
        disable_root: bool,
        users: [User<'key>; 1],
    }
    #[derive(Serialize)]
    struct User<'key> {
        name: &'key str,
        ssh_authorized_keys: [&'key str; 1],
    }

    let provider = Provider::Digitalocean;
    let operation = "create a Droplet";
    let root = UserName::default();
    let cloud = CloudConfig { disable_root: false, users: [User { name: root.as_ref(), ssh_authorized_keys: [ssh_key] }] };
    let cloud = serde_json::to_string(&cloud).map_err(sdk(provider, "serialize Droplet cloud-init user data")).map_err(DropletLaunchError::Rejected)?;
    let image = image.parse::<i64>().map_or_else(|_| SingleDropletRequestImage::Variant0(image.to_owned()), SingleDropletRequestImage::from);
    let body = DropletsCreateBody::SingleDropletRequest {
        name: name.parse().map_err(sdk(provider, "encode a Droplet name")).map_err(DropletLaunchError::Rejected)?,
        region: Some(region.to_owned()),
        size: size.to_owned(),
        image,
        ipv6,
        vpc_uuid: vpc.map(str::to_owned),
        tags: Some(vec![ownership.to_owned()]),
        user_data: Some(format!("#cloud-config\n{cloud}\n")),
        backup_policy: None,
        backups: false,
        monitoring: false,
        private_networking: false,
        public_networking: true,
        ssh_keys: Vec::new(),
        volumes: Vec::new(),
        with_droplet_agent: None,
    };
    let client = account(token).map_err(DropletLaunchError::Rejected)?;
    let answer = match client.droplets_create(&body).await {
        Ok(answer) => Ok(answer.into_inner()),
        Err(rsdo::Error::UnexpectedResponse(response)) => {
            let status = response.status();
            let call = Call::request(provider, response.url());
            let message = response.text().await.unwrap_or_else(|error| error.to_string());
            let error = VendorsError::Answered { call, status, body: message };
            Err(match status {
                StatusCode::BAD_REQUEST | StatusCode::UNAUTHORIZED | StatusCode::PAYMENT_REQUIRED | StatusCode::FORBIDDEN | StatusCode::UNPROCESSABLE_ENTITY | StatusCode::TOO_MANY_REQUESTS =>
                    DropletLaunchError::Rejected(error),
                _ => DropletLaunchError::Unconfirmed(error),
            })
        }
        Err(error @ rsdo::Error::InvalidRequest(_)) => Err(DropletLaunchError::Rejected(sdk(provider, operation)(error))),
        Err(error) => Err(DropletLaunchError::Unconfirmed(sdk(provider, operation)(error))),
    }?;
    let unexpected = sdk(provider, operation);
    match answer {
        DropletsCreateResponse::SingleDropletResponse { droplet, links } if droplet.name.eq_ignore_ascii_case(name) => {
            let action = links.actions.into_iter().filter(|link| link.rel.as_deref() == Some("create")).filter_map(|link| NonZero::new(link.id?.try_into().ok()?)).unique().exactly_one().ok();
            identity(droplet.id, operation).map(|id| DropletLaunch { id: id.to_string(), action })
        }
        DropletsCreateResponse::SingleDropletResponse { droplet, .. } => Err(unexpected(format!("requested `{name}`, received Droplet {} named `{}`", droplet.id, droplet.name))),
        DropletsCreateResponse::MultipleDropletResponse { droplets, .. } => Err(unexpected(format!("requested one Droplet, received {}", droplets.iter().map(|droplet| droplet.id).format(", ")))),
    }
    .map_err(DropletLaunchError::Unconfirmed)
}

pub(super) async fn launch(id: &str, action: NonZero<u64>, token: &str) -> Result<bool, VendorsError> {
    let operation = "read the Droplet create action";
    let provider = Provider::Digitalocean;
    let id = id.parse::<NonZero<u64>>().map_err(sdk(provider, operation))?;
    let answer = account(token)?.droplet_actions_get(id, action).await.map_err(sdk(provider, operation))?.into_inner();
    let received = answer
        .action
        .filter(|received| {
            received.id.and_then(|action_id| u64::try_from(action_id).ok()) == Some(action.get())
                && received.resource_id.is_none_or(|resource| u64::try_from(resource).ok() == Some(id.get()))
                && received.type_.as_deref().is_none_or(|kind| kind == "create")
        })
        .ok_or_else(|| sdk(provider, operation)(format!("Droplet {id} did not report action {action}")))?;
    match received.status {
        DropletActionsGetResponseActionStatus::InProgress => Ok(false),
        DropletActionsGetResponseActionStatus::Completed => Ok(true),
        DropletActionsGetResponseActionStatus::Errored => Err(sdk(provider, operation)(format!("Droplet {id} creation failed in action {action}"))),
    }
}

fn identity(id: i64, operation: &'static str) -> Result<NonZero<u64>, VendorsError> {
    u64::try_from(id).ok().and_then(NonZero::new).ok_or_else(|| sdk(Provider::Digitalocean, operation)(format!("DigitalOcean returned invalid Droplet ID {id}")))
}
