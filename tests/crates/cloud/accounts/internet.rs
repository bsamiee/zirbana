use core::error::Error;
use core::fmt::Debug;
use core::net::Ipv4Addr;
use core::sync::atomic::{AtomicUsize, Ordering};
use core::time::Duration;
use std::collections::BTreeMap;
use std::ffi::OsString;
use std::io::{self, Write as _};
use std::net::TcpListener;
use std::sync::nonpoison::{Mutex, MutexGuard};
use std::sync::Arc;
use std::thread;

use async_trait::async_trait;
use futures::FutureExt;
use futures::future::BoxFuture;
use http::header::RETRY_AFTER;
use http::{Method, Request, Response, StatusCode};
use http_body_util::{BodyExt, Full};
use hyper::body::{Bytes, Incoming};
use hyper::rt::{Read, Write};
use hyper::server::conn::http1;
use hyper::service::service_fn;
use hyper_util::rt::TokioIo;
use rcgen::{BasicConstraints, CertificateParams, CertifiedIssuer, DnType, IsCa, KeyPair, PKCS_RSA_SHA256};
use serde_json::{Value, json};
use tempfile::NamedTempFile;
use tokio::runtime::{Builder, Runtime};
use tokio::task::spawn_blocking;
use tokio::time::advance;
use tokio_rustls::TlsAcceptor;
use tokio_rustls::rustls::ServerConfig;
use tokio_rustls::rustls::crypto::aws_lc_rs;
use tokio_rustls::rustls::pki_types::PrivateKeyDer;
use zirbana_faults::{Fault, Line};

// --- [VALUES] --------------------------------------------------------------------------

const INSTANT: Duration = Duration::from_millis(1);

// --- [TYPES] ---------------------------------------------------------------------------

pub type Outcome<T = ()> = Result<T, Box<dyn Error>>;

pub type Reply = Response<Bytes>;

#[async_trait]
pub trait Cloud: Debug + Send + Sync {
    async fn answer(&self, request: Request<Bytes>) -> Reply;

    async fn reset(&self) -> Outcome;

    fn is_near(&self) -> bool { true }

    fn is_reached(&self) -> bool { true }

    fn refusal(&self, status: StatusCode) -> Reply { reply(status, "{}") }

    fn writes(&self, request: &Request<Bytes>) -> bool { request.method() != Method::GET }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, derive_more::Display)]
pub enum Loss {
    Closed,
    Garbled,
    Throttled,
    Denied,
}

impl Loss {
    pub const EVERY: [(Fault, Self); 5] =
        [(Fault::Unanswered, Self::Closed), (Fault::Unanswered, Self::Garbled), (Fault::Unsent, Self::Closed), (Fault::Unsent, Self::Throttled), (Fault::Unsent, Self::Denied)];
}

#[derive(Debug, Clone)]
struct Cut {
    line: Arc<Line>,
    loss: Loss,
    spares_reads: bool,
}

#[derive(derive_more::Debug)]
pub struct Internet {
    cloud: Box<dyn Cloud>,
    #[debug(skip)]
    authority: CertifiedIssuer<'static, KeyPair>,
    cut: Mutex<Option<Cut>>,
    written: AtomicUsize,
    pub address: String,
}

#[derive(Debug)]
pub struct Answers(pub fn(&Request<Bytes>) -> Option<Value>);

#[async_trait]
impl Cloud for Answers {
    async fn answer(&self, request: Request<Bytes>) -> Reply {
        match (self.0)(&request) {
            None => reply(StatusCode::NOT_FOUND, "{}"),
            Some(Value::String(text)) => reply(StatusCode::OK, text),
            Some(body) => reply(StatusCode::OK, body.to_string()),
        }
    }

    async fn reset(&self) -> Outcome { Ok(()) }
}

#[derive(Debug)]
pub struct Unplugged;

#[async_trait]
impl Cloud for Unplugged {
    async fn answer(&self, _: Request<Bytes>) -> Reply { reply(StatusCode::NOT_FOUND, "") }

    async fn reset(&self) -> Outcome { Ok(()) }

    fn is_reached(&self) -> bool { false }
}

#[derive(Debug)]
pub struct Moto {
    address: String,
    is_enveloped: bool,
    tokens: Mutex<BTreeMap<String, Bytes>>,
}

impl Moto {
    #[must_use]
    pub fn ec2(address: String) -> Self { Self { address, is_enveloped: false, tokens: Mutex::default() } }

    #[must_use]
    pub fn route53(address: String) -> Self { Self { is_enveloped: true, ..Self::ec2(address) } }

    #[must_use]
    pub fn rds(address: String) -> Self { Self::route53(address) }

    fn tokens(&self) -> MutexGuard<'_, BTreeMap<String, Bytes>> { self.tokens.lock() }
}

#[async_trait]
impl Cloud for Moto {
    async fn answer(&self, request: Request<Bytes>) -> Reply {
        let (head, body) = request.into_parts();
        let token = str::from_utf8(&body).ok().and_then(|form| form.split('&').find_map(|field| field.strip_prefix("ClientToken="))).map(str::to_owned);
        if let Some(answered) = token.as_ref().and_then(|token| self.tokens().get(token).cloned()) {
            return reply(StatusCode::OK, answered);
        }
        let forwarded = reqwest::Client::new().request(head.method, format!("{}{}", self.address, head.uri)).headers(head.headers).body(body);
        match forwarded.send().await {
            Err(error) => reply(StatusCode::BAD_GATEWAY, error.to_string()),
            Ok(answer) => {
                let status = answer.status();
                let answered = answer.bytes().await.unwrap_or_default();
                self.tokens().extend(token.filter(|_| status.is_success()).map(|token| (token, answered.clone())));
                reply(status, answered)
            }
        }
    }

    async fn reset(&self) -> Outcome {
        self.tokens().clear();
        Ok(reqwest::Client::new().post(format!("{}/moto-api/reset", self.address)).send().await?.error_for_status().map(drop)?)
    }

    fn is_near(&self) -> bool { false }

    fn refusal(&self, status: StatusCode) -> Reply {
        let (status, code) = if status == StatusCode::TOO_MANY_REQUESTS { (StatusCode::SERVICE_UNAVAILABLE, "RequestLimitExceeded") } else { (status, "AccessDenied") };
        let error = format!("<Error><Code>{code}</Code><Message>{code}</Message></Error>");
        reply(status, if self.is_enveloped { format!("<ErrorResponse>{error}</ErrorResponse>") } else { format!("<Response><Errors>{error}</Errors></Response>") })
    }

    fn writes(&self, request: &Request<Bytes>) -> bool {
        let is_read = request.method() == Method::GET || request.uri().path().ends_with("/tags/hostedzone") || request.body().starts_with(b"Action=Describe");
        !is_read
    }
}

// --- [OPERATIONS] ----------------------------------------------------------------------

pub fn reply(status: StatusCode, body: impl Into<Bytes>) -> Reply {
    let mut answer = Response::new(body.into());
    *answer.status_mut() = status;
    answer
}

pub fn google_key(project: &str) -> Outcome<String> {
    let key = KeyPair::generate_for(&PKCS_RSA_SHA256)?.serialize_pem();
    Ok(json!({ "type": "service_account", "project_id": project, "client_email": format!("deploy@{project}.iam.gserviceaccount.com"), "private_key_id": "1", "private_key": key }).to_string())
}

pub fn online(cloud: impl Cloud + 'static, run: impl AsyncFnOnce(&Internet) -> Outcome) -> Outcome { connected(cloud, |internet, runtime| runtime.block_on(run(internet))) }

pub fn connected(cloud: impl Cloud + 'static, run: impl FnOnce(&Internet, &Runtime) -> Outcome) -> Outcome {
    let listener = TcpListener::bind((Ipv4Addr::LOCALHOST, 0))?;
    listener.set_nonblocking(true)?;
    let mut issuer = CertificateParams::default();
    issuer.is_ca = IsCa::Ca(BasicConstraints::Unconstrained);
    let authority = CertifiedIssuer::self_signed(issuer, KeyPair::generate()?)?;
    let mut trusted = NamedTempFile::new()?;
    trusted.write_all(authority.pem().as_bytes())?;
    let address = format!("http://{}", listener.local_addr()?);
    let proxied = ["https_proxy", "HTTPS_PROXY"].map(|name| (name, Some(OsString::from(&address))));
    let variables = proxied.into_iter().chain([("SSL_CERT_FILE", Some(trusted.path().into())), ("NO_PROXY", None), ("no_proxy", None)]).collect::<Vec<_>>();
    let is_near = cloud.is_near();
    let internet = Arc::new(Internet { cloud: Box::new(cloud), authority, cut: Mutex::default(), written: AtomicUsize::new(0), address });
    temp_env::with_vars(variables, || {
        let runtime = Builder::new_current_thread().enable_all().start_paused(is_near).build()?;
        runtime.block_on(async {
            let listener = tokio::net::TcpListener::from_std(listener)?;
            let server = Arc::clone(&internet);
            drop(tokio::spawn(async move {
                while let Ok((stream, _)) = listener.accept().await
                    && stream.set_nodelay(true).is_ok()
                {
                    drop(tokio::spawn(Arc::clone(&server).serve(TokioIo::new(stream))));
                }
            }));
            drop(tokio::spawn(async move {
                while is_near && spawn_blocking(|| thread::sleep(INSTANT)).await.is_ok() {
                    advance(INSTANT * 1_000).await;
                }
            }));
            internet.reset().await
        })?;
        run(&internet, &runtime)
    })
}

impl Internet {
    pub async fn losing<T>(&self, line: &Arc<Line>, loss: Loss, work: impl Future<Output = T>) -> T { self.cutting(Cut { line: Arc::clone(line), loss, spares_reads: false }, work).await }

    pub async fn losing_writes<T>(&self, line: &Arc<Line>, loss: Loss, work: impl Future<Output = T>) -> T { self.cutting(Cut { line: Arc::clone(line), loss, spares_reads: true }, work).await }

    async fn cutting<T>(&self, cut: Cut, work: impl Future<Output = T>) -> T {
        *self.cut() = Some(cut);
        let answer = work.await;
        *self.cut() = None;
        answer
    }

    #[must_use]
    pub fn losses(&self) -> &'static [(Fault, Loss)] { if self.cloud.is_near() { &Loss::EVERY } else { &[(Fault::Unanswered, Loss::Closed), (Fault::Unsent, Loss::Throttled)] } }

    #[must_use]
    pub fn misreads(&self) -> &'static [(Fault, Loss)] {
        const MISREADS: [(Fault, Loss); 3] = [(Fault::Unsent, Loss::Closed), (Fault::Unsent, Loss::Denied), (Fault::Unanswered, Loss::Garbled)];
        if self.cloud.is_near() { &MISREADS } else { MISREADS.split_at(2).0 }
    }

    pub fn written(&self) -> usize { self.written.swap(0, Ordering::Relaxed) }

    pub async fn reset(&self) -> Outcome {
        self.cloud.reset().await?;
        self.written();
        Ok(())
    }

    fn cut(&self) -> MutexGuard<'_, Option<Cut>> { self.cut.lock() }

    fn serve(self: Arc<Self>, stream: impl Read + Write + Send + Unpin + 'static) -> BoxFuture<'static, ()> {
        let service = service_fn(move |request| Arc::clone(&self).respond(request));
        http1::Builder::new().serve_connection(stream, service).with_upgrades().map(drop).boxed()
    }

    async fn respond(self: Arc<Self>, request: Request<Incoming>) -> io::Result<Response<Full<Bytes>>> {
        if request.method() == Method::CONNECT && !self.cloud.is_reached() {
            return Ok(reply(StatusCode::BAD_GATEWAY, "").map(Full::new));
        }
        if request.method() == Method::CONNECT {
            let host = request.uri().host().unwrap_or_default().to_owned();
            let acceptor = self.acceptor(host).map_err(io::Error::other)?;
            drop(tokio::spawn(async move {
                if let Ok(tunnel) = hyper::upgrade::on(request).await
                    && let Ok(stream) = acceptor.accept(TokioIo::new(tunnel)).await
                {
                    self.serve(TokioIo::new(stream)).await;
                }
            }));
            return Ok(Response::default());
        }
        let (head, body) = request.into_parts();
        let whole = Request::from_parts(head, body.collect().await.map_err(io::Error::other)?.to_bytes());
        let is_write = self.cloud.writes(&whole);
        let cut = self.cut().clone().filter(|cut| is_write || !cut.spares_reads);
        let answering = async {
            self.written.fetch_add(usize::from(is_write), Ordering::Relaxed);
            let answer = self.cloud.answer(whole).await;
            Ok::<_, Option<Reply>>(answer)
        };
        let answer = match cut {
            None => answering.await,
            Some(Cut { line, loss, .. }) => line.call(answering, || self.lost(loss)).await,
        };
        answer.or_else(|lost| lost.ok_or_else(|| io::ErrorKind::ConnectionAborted.into())).map(|answer| answer.map(Full::new))
    }

    fn lost(&self, loss: Loss) -> Option<Reply> {
        match loss {
            Loss::Closed => None,
            Loss::Garbled => Some(reply(StatusCode::OK, "<html>")),
            Loss::Denied => Some(self.cloud.refusal(StatusCode::FORBIDDEN)),
            Loss::Throttled => {
                let mut answer = self.cloud.refusal(StatusCode::TOO_MANY_REQUESTS);
                answer.headers_mut().insert(RETRY_AFTER, 0.into());
                Some(answer)
            }
        }
    }

    fn acceptor(&self, host: String) -> Result<TlsAcceptor, Box<dyn Error + Send + Sync>> {
        let key = KeyPair::generate()?;
        let mut leaf = CertificateParams::new([host.clone()])?;
        leaf.distinguished_name.push(DnType::CommonName, host);
        let certificate = leaf.signed_by(&key, &self.authority)?;
        let config = ServerConfig::builder_with_provider(Arc::new(aws_lc_rs::default_provider()))
            .with_safe_default_protocol_versions()?
            .with_no_client_auth()
            .with_single_cert(vec![certificate.der().clone()], PrivateKeyDer::try_from(key.serialize_der())?)?;
        Ok(TlsAcceptor::from(Arc::new(config)))
    }
}
