use zirbana_declarations::{App, Container, Daemon, Lifecycle, Process, Ready, Signal, Stop, Unnamed, app, bucket, container, daemon, image, kv, postgres};
#[cfg(target_os = "linux")]
use zirbana_placement::catalog::ServiceEngine;

use super::BUSYBOX;

// --- [FIXTURES] ------------------------------------------------------------------------

pub(crate) fn kill_on_stop() -> Lifecycle { Lifecycle::new().stop(Stop::new().signal(Signal::Kill).within("1s")) }

pub(crate) const fn serve(word: &str) -> [&str; 4] { ["sh", "-c", r#"mkdir -p /www && printf %s "$0" >/www/index.html && exec httpd -f -p 8080 -h /www"#, word] }

// --- [PROCESSES]

pub(crate) fn httpd(word: &str) -> Process { Process::new().entry(serve(word)).keep(kill_on_stop().ready(Ready::tcp(8080))) }

pub(crate) fn file_server(folder: &str) -> Process { Process::new().entry(["httpd", "-f", "-p", "8080", "-h", folder]).port(8080).keep(kill_on_stop()) }

pub(crate) fn idle() -> Process { Process::new().entry(["tail", "-f", "/dev/null"]).keep(kill_on_stop()) }

// --- [APPS]

pub(crate) fn site(name: &str, word: &str) -> App { app(name, image(BUSYBOX)).processes("web", httpd(word).port(8080)) }

pub(crate) fn unrouted(name: &str, word: &str) -> App { app(name, image(BUSYBOX)).processes("web", httpd(word)) }

#[cfg(target_os = "linux")]
pub(crate) fn client(name: &str, engine: ServiceEngine) -> App { app(name, image(engine.image().to_string())) }

pub(crate) fn tenant(name: &str) -> App { app(name, image(BUSYBOX)).resources("db", postgres()).resources("cart", kv()).resources("files", bucket(Unnamed)) }

// --- [SERVICES]

pub(crate) fn site_container(name: &str, word: &str) -> Container { container(name, BUSYBOX).command(serve(word)).port(8080).keep(kill_on_stop().ready(Ready::tcp(8080))) }

pub(crate) fn idle_container(name: &str) -> Container { container(name, BUSYBOX).command(["tail", "-f", "/dev/null"]).keep(kill_on_stop()) }

pub(crate) fn idle_daemon(name: &str) -> Daemon { daemon(name, ["tail", "-f", "/dev/null"]) }
