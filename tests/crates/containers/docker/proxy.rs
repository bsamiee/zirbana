use std::io;
use std::path::Path;
use std::sync::{Arc, OnceLock, nonpoison::Mutex};

use http::{Method, Uri};
use tempfile::TempDir;
use tokio::runtime::{Builder, Runtime};
use tokio_util::task::AbortOnDropHandle;
use url::form_urlencoded;
use zirbana_docker::{Docker, DockerError, Host, ProjectClient};
use zirbana_faults::{Failpoint, wire};
use zirbana_filesystem::existing;

// --- [TYPES] ---------------------------------------------------------------------------

#[derive(Debug, Clone, PartialEq, Eq, derive_more::IsVariant)]
pub enum Call {
    Create { name: Option<String> },
    Start { container: String },
    Stop { container: String },
    Kill { container: String },
    Restart { container: String },
    Pause { container: String },
    Unpause { container: String },
    Update { container: String },
    Remove { container: String },
    Rename { container: String, name: String },
    Wait { container: String, is_removal: bool },
    Upload { container: String, path: String },
    Exec { container: String },
    CreateNetwork,
    Connect { network: String },
    Disconnect { network: String },
    RemoveNetwork { network: String },
    CreateVolume,
    RemoveVolume { volume: String },
    Read { path: String },
    Other { method: Method, path: String },
}

impl Call {
    fn new(method: &Method, uri: &Uri) -> Self {
        let segments = uri.path().split('/').skip_while(|segment| segment.is_empty() || segment.starts_with("v1.")).collect::<Vec<_>>();
        let path = format!("/{}", segments.join("/"));
        let field = |name: &str| form_urlencoded::parse(uri.query().unwrap_or_default().as_bytes()).find(|(key, _)| key == name).map(|(_, value)| value.into_owned());
        match (method, segments.as_slice()) {
            (&(Method::GET | Method::HEAD), _) => Self::Read { path },
            (&Method::POST, ["containers", "create"]) => Self::Create { name: field("name") },
            (&Method::POST, &["containers", container, "start"]) => Self::Start { container: container.into() },
            (&Method::POST, &["containers", container, "stop"]) => Self::Stop { container: container.into() },
            (&Method::POST, &["containers", container, "kill"]) => Self::Kill { container: container.into() },
            (&Method::POST, &["containers", container, "restart"]) => Self::Restart { container: container.into() },
            (&Method::POST, &["containers", container, "pause"]) => Self::Pause { container: container.into() },
            (&Method::POST, &["containers", container, "unpause"]) => Self::Unpause { container: container.into() },
            (&Method::POST, &["containers", container, "update"]) => Self::Update { container: container.into() },
            (&Method::DELETE, &["containers", container]) => Self::Remove { container: container.into() },
            (&Method::POST, &["containers", container, "rename"]) => Self::Rename { container: container.into(), name: field("name").unwrap_or_default() },
            (&Method::POST, &["containers", container, "wait"]) => Self::Wait { container: container.into(), is_removal: field("condition").as_deref() == Some("removed") },
            (&Method::PUT, &["containers", container, "archive"]) => Self::Upload { container: container.into(), path: field("path").unwrap_or_default() },
            (&Method::POST, &["containers", container, "exec"]) => Self::Exec { container: container.into() },
            (&Method::POST, ["networks", "create"]) => Self::CreateNetwork,
            (&Method::POST, &["networks", network, "connect"]) => Self::Connect { network: network.into() },
            (&Method::POST, &["networks", network, "disconnect"]) => Self::Disconnect { network: network.into() },
            (&Method::DELETE, &["networks", network]) => Self::RemoveNetwork { network: network.into() },
            (&Method::POST, ["volumes", "create"]) => Self::CreateVolume,
            (&Method::DELETE, &["volumes", volume]) => Self::RemoveVolume { volume: volume.into() },
            _ => Self::Other { method: method.clone(), path },
        }
    }

    pub const fn is_write(&self) -> bool { !self.is_read() }
}

#[derive(Debug, Clone)]
pub struct Proxy {
    pub socket: Arc<Path>,
    upstream: Arc<Path>,
    serving: Arc<Mutex<Option<AbortOnDropHandle<io::Result<()>>>>>,
    _folder: Option<Arc<TempDir>>,
}

impl Proxy {
    pub fn new(upstream: &Path) -> io::Result<Self> {
        let folder = TempDir::new_in("/tmp")?;
        let proxy = Self::at(&folder.path().join("docker.sock"), upstream)?;
        Ok(Self { _folder: Some(folder.into()), ..proxy })
    }

    pub fn at(socket: &Path, upstream: &Path) -> io::Result<Self> {
        let proxy = Self { socket: socket.into(), upstream: upstream.into(), serving: Arc::default(), _folder: None };
        proxy.serve(wire::relay).map(|()| proxy)
    }

    pub fn intercept(&self, point: &Arc<Failpoint>, is_effect: impl Fn(&Call) -> bool + Clone + Send + Sync + 'static) -> io::Result<Interception> {
        self.serve(|socket, upstream| wire::http(socket, upstream, point, move |method, uri| is_effect(&Call::new(method, uri))))?;
        Ok(Interception(self.clone()))
    }

    pub fn withdraw(&self) -> io::Result<Interception> { self.close().map(|()| Interception(self.clone())) }

    fn serve(&self, start: impl FnOnce(&Path, &Path) -> io::Result<AbortOnDropHandle<io::Result<()>>>) -> io::Result<()> {
        self.close()?;
        *self.serving.lock() = Some(beside(|| start(&self.socket, &self.upstream))?);
        Ok(())
    }

    fn close(&self) -> io::Result<()> {
        drop(self.serving.lock().take());
        existing(fs_err::remove_file(&self.socket)).map(drop)
    }
}

#[derive(Debug)]
#[must_use = "the proxy passes everything on again once this is dropped"]
pub struct Interception(Proxy);

impl Drop for Interception {
    fn drop(&mut self) { drop(self.0.serve(wire::relay)); }
}

// --- [OPERATIONS] ----------------------------------------------------------------------

pub fn intercepted(engine: &ProjectClient, point: &Arc<Failpoint>, is_effect: impl Fn(&Call) -> bool + Clone + Send + Sync + 'static) -> Result<(ProjectClient, Interception), DockerError> {
    let proxy = Proxy::new(engine.host().local_socket().ok_or_else(|| io::Error::other("the engine has no local socket"))?)?;
    let interception = proxy.intercept(point, is_effect)?;
    Ok((ProjectClient { docker: Docker::connect(Host::socket(&proxy.socket))?, ..engine.clone() }, interception))
}

pub fn beside<T>(start: impl FnOnce() -> io::Result<T>) -> io::Result<T> {
    static BESIDE: OnceLock<Runtime> = OnceLock::new();
    let _context = BESIDE.get_or_try_init(|| Builder::new_multi_thread().worker_threads(1).enable_all().build())?.enter();
    start()
}
