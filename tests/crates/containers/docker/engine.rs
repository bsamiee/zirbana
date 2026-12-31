use core::{error::Error, future::ready, pin::pin};
use std::{io, path::Path};

use axum::Router;
use bollard::models::ContainerCreateBody;
use bollard::query_parameters::{CreateContainerOptions, RemoveContainerOptions};
use futures::TryStreamExt;
use futures::future::{Either, select};
use http::{StatusCode, Uri};
use jiff::Timestamp;
use serde_json::json;
use tokio::net::UnixListener;
use tokio_util::task::AbortOnDropHandle;
use uuid::Uuid;
use zirbana_docker::containers::{events::ContainerEvent, temporary::IMAGES};
use zirbana_docker::{Label, ProjectClient};

// --- [TYPES] ---------------------------------------------------------------------------

#[derive(Debug, Clone)]
pub struct Engine<'text> {
    pub status: StatusCode = StatusCode::OK,
    pub id: &'text str,
    pub volumes: Vec<String> = Vec::new(),
    pub warning: &'text str = "",
}

impl Engine<'_> {
    pub fn serve(&self, socket: &Path) -> io::Result<AbortOnDropHandle<io::Result<()>>> {
        let volumes = self.volumes.iter().map(|name| json!({ "Name": name, "Driver": "local", "Mountpoint": "/", "Labels": {}, "Scope": "local", "Options": {} })).collect::<Vec<_>>();
        let (status, info, listed) = (self.status, json!({ "ID": self.id }).to_string(), json!({ "Volumes": volumes, "Warnings": [self.warning] }).to_string());
        let router = Router::new().fallback(async move |asked: Uri| match asked.path().rsplit('/').next() {
            Some("info") => (status, info),
            Some("volumes") => (StatusCode::OK, listed),
            Some("networks" | "json") => (StatusCode::OK, "[]".to_owned()),
            _ => (StatusCode::NOT_FOUND, json!({ "message": "absent" }).to_string()),
        });
        serve(socket, router)
    }
}

// --- [OPERATIONS] ----------------------------------------------------------------------

pub fn serve(socket: &Path, router: Router) -> io::Result<AbortOnDropHandle<io::Result<()>>> {
    Ok(AbortOnDropHandle::new(tokio::spawn(axum::serve(UnixListener::bind(socket)?, router).into_future())))
}

pub fn events_during<T>(engine: &ProjectClient, work: impl Future<Output = T>) -> impl Future<Output = Result<(T, Vec<ContainerEvent>), Box<dyn Error>>> {
    let work = Box::pin(work);
    async move {
        let (api, project) = (engine.api(), &engine.project);
        let since = api.info().await?.system_time.ok_or("Docker told no time")?.parse::<Timestamp>()?;
        let image = engine.acquire(&IMAGES.curl, None).await?.id.to_string();
        let marker = project.container_name(Uuid::new_v4().simple());
        let labels = project.labels().into_iter().chain([(project.namespace.key(Label::Invocation), marker.clone())]).collect();
        let working = async {
            let done = work.await;
            let options = CreateContainerOptions { name: Some(marker.clone()), ..CreateContainerOptions::default() };
            let marked = api.create_container(Some(options), ContainerCreateBody { image: Some(image), labels: Some(labels), ..ContainerCreateBody::default() }).await?;
            api.remove_container(&marked.id, None::<RemoveContainerOptions>).await?;
            Ok::<_, Box<dyn Error>>(done)
        };
        let events = engine.events(since).err_into::<Box<dyn Error>>().try_take_while(|event| ready(Ok(event.name != marker))).try_collect::<Vec<_>>();
        match select(pin!(working), pin!(events)).await {
            Either::Left((done, events)) => Ok((done?, events.await?)),
            Either::Right((events, working)) => {
                let done = working.await?;
                Ok((done, events?))
            }
        }
    }
}
