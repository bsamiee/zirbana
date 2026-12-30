use core::iter;
use std::path::Path;
use std::process::{Command, Stdio};
use std::{env, io};

use http::StatusCode;
use http::header::{CONTENT_ENCODING, CONTENT_TYPE};
use tokio::{io::AsyncWriteExt, process};
use zirbana_accounts_tests::{Bytes, Outcome, Reply, Request, reply};

// --- [OPERATIONS] ----------------------------------------------------------------------

fn command() -> Command {
    let mut git = Command::new("git");
    git.env_clear().envs(env::var_os("PATH").map(|path| ("PATH", path)));
    git
}

pub fn git(folder: &Path, arguments: &[&str]) -> Outcome<String> {
    fs_err::create_dir_all(folder)?;
    let identity = ["-c", "user.name=Acme", "-c", "user.email=team@acme.example", "-c", "init.defaultBranch=main"];
    let output = command().current_dir(folder).args(identity).args(arguments).output()?;
    output.status.success().ok_or_else(|| format!("git {arguments:?} in {}: {}", folder.display(), String::from_utf8_lossy(&output.stderr)))?;
    Ok(String::from_utf8(output.stdout)?.trim().to_owned())
}

pub fn committed(folder: &Path, files: &[(&str, &str)], submodules: &[(&str, &str, &str)]) -> Outcome<String> {
    (!fs_err::exists(folder.join(".git"))?).then(|| git(folder, &["init", "--quiet"])).transpose()?;
    let modules = submodules.iter().map(|(path, url, _)| format!("[submodule \"{path}\"]\n\tpath = {path}\n\turl = {url}\n")).collect::<Vec<_>>().concat();
    let modules = Some((".gitmodules", modules.as_str())).filter(|(_, modules)| !modules.is_empty());
    for (path, text) in files.iter().copied().chain(modules) {
        let file = folder.join(path);
        fs_err::create_dir_all(file.parent().ok_or("missing parent directory")?)?;
        fs_err::write(file, text)?;
    }
    git(folder, &["add", "--all"])?;
    let links = submodules.iter().map(|(path, _, commit)| format!("160000,{commit},{path}")).collect::<Vec<_>>();
    let linking = iter::chain(["update-index", "--add"], links.iter().flat_map(|link| ["--cacheinfo", link])).collect::<Vec<_>>();
    (!links.is_empty()).then(|| git(folder, &linking)).transpose()?;
    git(folder, &["commit", "--quiet", "--message", "Change"])?;
    git(folder, &["rev-parse", "HEAD"])
}

pub(super) async fn http_backend(root: &Path, host: &str, request: &Request<Bytes>) -> io::Result<Reply> {
    let headers = [("CONTENT_TYPE", CONTENT_TYPE.as_str()), ("HTTP_CONTENT_ENCODING", CONTENT_ENCODING.as_str()), ("GIT_PROTOCOL", "git-protocol")];
    let mut backend = process::Command::from(command())
        .arg("http-backend")
        .env("GIT_PROJECT_ROOT", root)
        .env("GIT_HTTP_EXPORT_ALL", "1")
        .env("REQUEST_METHOD", request.method().as_str())
        .env("PATH_INFO", format!("/{host}{}", request.uri().path()))
        .env("QUERY_STRING", request.uri().query().unwrap_or_default())
        .env("CONTENT_LENGTH", request.body().len().to_string())
        .envs(headers.into_iter().filter_map(|(name, field)| Some((name, request.headers().get(field)?.to_str().ok()?))))
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .spawn()?;
    backend.stdin.take().ok_or(io::ErrorKind::BrokenPipe)?.write_all(request.body()).await?;
    let mut output = Bytes::from(backend.wait_with_output().await?.stdout);
    let end = output.array_windows().position(|separator| separator == b"\r\n\r\n").ok_or(io::ErrorKind::UnexpectedEof)?;
    let fields = output.split_to(end);
    let fields = String::from_utf8_lossy(&fields);
    let header = |prefix: &str| fields.lines().rev().find_map(|line| line.strip_prefix(prefix));
    let status = header("Status: ").and_then(|status| status.get(..3)?.parse().ok()).unwrap_or(StatusCode::OK);
    let mut response = reply(status, output.slice(4..));
    response.headers_mut().extend(header("Content-Type: ").and_then(|value| Some((CONTENT_TYPE, value.parse().ok()?))));
    Ok(response)
}
