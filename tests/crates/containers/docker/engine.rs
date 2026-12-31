use std::io;
use std::path::{Path, PathBuf};
use std::sync::Arc;

use axum::Router;
use http::{Method, StatusCode, Uri};
use serde_json::json;
use tempfile::TempDir;
use tokio::net::UnixListener;
use tokio_util::task::AbortOnDropHandle;
use zirbana_faults::{Failpoint, wire};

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

#[derive(Debug)]
pub struct Proxy {
    pub socket: PathBuf,
    _serving: AbortOnDropHandle<io::Result<()>>,
    _folder: TempDir,
}

impl Proxy {
    pub fn new(upstream: &Path, point: &Arc<Failpoint>, is_effect: impl Fn(&Method, &Uri) -> bool + Clone + Send + Sync + 'static) -> io::Result<Self> {
        let folder = TempDir::new_in("/tmp")?;
        let socket = folder.path().join("docker.sock");
        let serving = wire::http(&socket, upstream, point, is_effect)?;
        Ok(Self { socket, _serving: serving, _folder: folder })
    }
}

// --- [OPERATIONS] ----------------------------------------------------------------------

pub fn serve(socket: &Path, router: Router) -> io::Result<AbortOnDropHandle<io::Result<()>>> {
    Ok(AbortOnDropHandle::new(tokio::spawn(axum::serve(UnixListener::bind(socket)?, router).into_future())))
}
