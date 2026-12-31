use core::marker::PhantomData;
use core::{fmt, mem, result};
use std::io;

use reqwest::header::{ACCEPT, CONTENT_TYPE, COOKIE, HeaderMap};
use reqwest::{Certificate, Method, RequestBuilder, Response, StatusCode, Url, redirect};
use serde::{Serialize, Serializer, de::DeserializeOwned, ser};
use serde_json::Value;

use super::{Answer, CallError, Cause, Process, Result, authority};

// --- [TYPES] ---------------------------------------------------------------------------

// --- [CONNECTIONS]

#[derive(Clone)]
pub struct Connection {
    http: reqwest::Client,
    url: String,
    headers: HeaderMap,
}

impl Connection {
    pub fn new(process: &Process) -> io::Result<Self> {
        let builder = reqwest::Client::builder().redirect(redirect::Policy::none());
        let builder = match authority::read(process, Certificate::from_pem_bundle)? {
            Some(certificates) => builder.tls_certs_only(certificates),
            None => builder,
        };
        let http = builder.build().map_err(io::Error::other)?;
        Ok(Self::with_http(http, process))
    }

    pub fn with_http(http: reqwest::Client, process: &Process) -> Self {
        Self { http, url: process.url.clone(), headers: HeaderMap::new() }
    }

    pub fn with_headers(&self, headers: HeaderMap) -> Self {
        let mut connection = self.clone();
        connection.headers.extend(headers);
        connection
    }

    pub fn request(&self, method: Method, path: &str) -> Request<'_> {
        Request {
            headers: &self.headers,
            message: self.http.request(method, &self.url),
            path: path.to_owned(),
            query: Vec::new(),
            cookies: Vec::new(),
        }
    }
}

impl fmt::Debug for Connection {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        formatter.debug_struct("Connection").field("url", &self.url).finish_non_exhaustive()
    }
}

// --- [ENCODING]

type Member = (Option<String>, String);

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Style {
    Delimited,
    Exploded,
    Verbatim,
    Json,
}

pub struct Json<T>(pub T);

impl<T: Serialize> Serialize for Json<T> {
    fn serialize<S: Serializer>(&self, serializer: S) -> result::Result<S::Ok, S::Error> {
        match serde_json::to_value(&self.0).map_err(<S::Error as ser::Error>::custom)? {
            Value::Null => serializer.serialize_none(),
            value => serializer.collect_str(&value),
        }
    }
}

// --- [REQUESTS]

#[must_use = "`send` makes the call"]
pub struct Request<'call> {
    headers: &'call HeaderMap,
    message: RequestBuilder,
    path: String,
    query: Vec<String>,
    cookies: Vec<String>,
}

impl Request<'_> {
    pub(super) fn with(self, write: impl FnOnce(RequestBuilder) -> RequestBuilder) -> Self {
        Self { message: write(self.message), ..self }
    }

    // --- [PARAMETERS]

    pub fn path(
        self,
        name: &str,
        style: Style,
        value: &impl Serialize,
    ) -> result::Result<Self, Cause> {
        let text = joined(style, value, |part| escaped(part.as_bytes()))?.unwrap_or_default();
        let place = format!("{{{name}}}");
        let segments = self.path.split('/').map(|segment| {
            let filled = segment.replace(&place, &text);
            match filled.as_str() {
                "" | "." | ".." if filled != segment => {
                    Err(format!("`{name}` is {text:?}, which would call another address"))
                }
                _ => Ok(filled),
            }
        });
        let path = segments.collect::<result::Result<Vec<_>, _>>()?.join("/");
        Ok(Self { path, ..self })
    }

    pub fn query(
        mut self,
        name: &str,
        style: Style,
        value: &impl Serialize,
    ) -> result::Result<Self, Cause> {
        let pair = |name: &str, text: &str| format!("{}={text}", escaped(name.as_bytes()));
        match style {
            Style::Exploded => {
                self.query.extend(members(style, value)?.iter().map(|(key, text)| {
                    pair(key.as_deref().unwrap_or(name), &escaped(text.as_bytes()))
                }));
            }
            Style::Delimited | Style::Verbatim | Style::Json => {
                let text = joined(style, value, |part| escaped(part.as_bytes()))?;
                self.query.extend(text.map(|text| pair(name, &text)));
            }
        }
        Ok(self)
    }

    pub fn header(
        self,
        name: &str,
        style: Style,
        value: &impl Serialize,
    ) -> result::Result<Self, Cause> {
        Ok(match joined(style, value, str::to_owned)? {
            Some(text) => self.with(|message| message.header(name, text)),
            None => self,
        })
    }

    pub fn cookie(
        mut self,
        name: &str,
        style: Style,
        value: &impl Serialize,
    ) -> result::Result<Self, Cause> {
        let text = joined(style, value, |part| match style {
            Style::Verbatim => part.to_owned(),
            Style::Delimited | Style::Exploded | Style::Json => escaped(part.as_bytes()),
        })?;
        self.cookies.extend(text.map(|text| format!("{name}={text}")));
        Ok(self)
    }

    // --- [CONTENT]

    pub fn json(self, media_type: &str, body: &impl Serialize) -> result::Result<Self, Cause> {
        self.body(media_type, serde_json::to_vec(body)?)
    }

    pub fn form(
        self,
        write: impl FnOnce(Form) -> result::Result<Form, Cause>,
    ) -> result::Result<Self, Cause> {
        let Form(fields) = write(Form::default())?;
        self.body("application/x-www-form-urlencoded", fields.join("&"))
    }

    pub fn body(
        self,
        media_type: &str,
        body: impl Into<reqwest::Body>,
    ) -> result::Result<Self, Cause> {
        Ok(self.with(|message| message.header(CONTENT_TYPE, media_type).body(body)))
    }

    pub fn optional<T>(
        self,
        value: Option<T>,
        write: impl FnOnce(Self, T) -> result::Result<Self, Cause>,
    ) -> result::Result<Self, Cause> {
        match value {
            Some(value) => write(self, value),
            None => Ok(self),
        }
    }

    // --- [CALLS]

    pub fn accept(self, media_types: &str) -> Self {
        self.with(|message| message.header(ACCEPT, media_types))
    }

    pub async fn send<F>(self) -> Result<Reply<F>, F> {
        let Self { headers, message, path, query, cookies } = self;
        let message = match cookies.as_slice() {
            [] => message,
            cookies => message.header(COOKIE, cookies.join("; ")),
        };
        let (http, request) = message.headers(headers.clone()).build_split();
        let mut request = request.map_err(Cause::from)?;
        let base = request.url().as_str().trim_end_matches('/');
        let separator = if query.is_empty() { "" } else { "?" };
        let address = format!("{base}{path}{separator}{}", query.join("&"));
        *request.url_mut() = Url::parse(&address).map_err(Cause::from)?;
        match http.execute(request).await {
            Ok(response) => Ok(Reply { response, failure: PhantomData }),
            Err(error) if error.is_builder() => Err(CallError::Request(error.into())),
            Err(error) => Err(CallError::Transport(error)),
        }
    }
}

#[derive(Default)]
pub struct Form(Vec<String>);

impl Form {
    pub fn field(
        self,
        name: &str,
        values: impl IntoIterator<Item: Serialize>,
    ) -> result::Result<Self, Cause> {
        self.file(name, texts(values)?)
    }

    pub fn file(
        mut self,
        name: &str,
        contents: impl IntoIterator<Item: AsRef<[u8]>>,
    ) -> result::Result<Self, Cause> {
        let name = escaped(name.as_bytes());
        let contents = contents.into_iter();
        self.0.extend(contents.map(|content| format!("{name}={}", escaped(content.as_ref()))));
        Ok(self)
    }
}

// --- [ANSWERS]

pub struct Reply<F> {
    response: Response,
    failure: PhantomData<fn() -> F>,
}

impl<F> Reply<F> {
    pub fn status(&self) -> StatusCode {
        self.response.status()
    }

    fn media_type(&self) -> Option<String> {
        let stated = self.response.headers().get(CONTENT_TYPE)?;
        Some(essence(&String::from_utf8_lossy(stated.as_bytes())))
    }

    pub fn into_response(self) -> Response {
        self.response
    }

    pub async fn streamed(self, media_type: &str) -> Result<Response, F> {
        match self.media_type() {
            Some(stated) if stated == essence(media_type) => Ok(self.response),
            _ => Err(self.unexpected().await),
        }
    }

    pub async fn json<T: DeserializeOwned>(self) -> Result<T, F> {
        let is_json = self.media_type().is_none_or(|stated| {
            stated.is_empty() || stated.ends_with("/json") || stated.ends_with("+json")
        });
        self.read(|body| {
            if is_json {
                serde_json::from_slice(body).map_err(|error| Some(error.into()))
            } else {
                Err(None)
            }
        })
        .await
    }

    pub async fn text(self) -> Result<String, F> {
        self.read(|body| {
            let text = core::str::from_utf8(body);
            text.map(str::to_owned).map_err(|error| Some(error.into()))
        })
        .await
    }

    pub async fn bytes(self) -> Result<Vec<u8>, F> {
        self.whole().await.map(|answer| answer.body)
    }

    pub async fn unexpected(self) -> CallError<F> {
        match self.whole().await {
            Ok(answer) => CallError::Unexpected { answer: Box::new(answer), source: None },
            Err(error) => error,
        }
    }

    async fn read<T>(
        self,
        decode: impl FnOnce(&[u8]) -> result::Result<T, Option<Cause>>,
    ) -> Result<T, F> {
        let answer = self.whole().await?;
        decode(&answer.body)
            .map_err(|source| CallError::Unexpected { answer: Box::new(answer), source })
    }

    async fn whole(mut self) -> Result<Answer, F> {
        let (status, headers) = (self.status(), mem::take(self.response.headers_mut()));
        let body = self.response.bytes().await.map_err(CallError::<F>::Transport)?;
        Ok(Answer { status, headers, body: body.into() })
    }
}

// --- [OPERATIONS] ----------------------------------------------------------------------

fn members(style: Style, value: &impl Serialize) -> serde_json::Result<Vec<Member>> {
    Ok(match serde_json::to_value(value)? {
        Value::Null => Vec::new(),
        value if style == Style::Json => vec![(None, value.to_string())],
        Value::Array(items) => {
            items.into_iter().filter_map(text).map(|text| (None, text)).collect()
        }
        Value::Object(fields) => fields
            .into_iter()
            .filter_map(|(key, value)| Some((Some(key), text(value)?)))
            .collect(),
        value => text(value).map(|text| (None, text)).into_iter().collect(),
    })
}

fn joined(
    style: Style,
    value: &impl Serialize,
    write: impl Fn(&str) -> String,
) -> serde_json::Result<Option<String>> {
    let separator = if style == Style::Exploded { "=" } else { "," };
    let members = members(style, value)?;
    let members = members.iter().map(|(key, text)| {
        let parts = key.iter().chain([text]).map(|part| write(part));
        parts.collect::<Vec<_>>().join(separator)
    });
    let members = members.collect::<Vec<_>>();
    Ok((!members.is_empty()).then(|| members.join(",")))
}

pub(super) fn texts(
    values: impl IntoIterator<Item: Serialize>,
) -> serde_json::Result<Vec<String>> {
    let texts = values.into_iter().map(|value| serde_json::to_value(value).map(text));
    texts.filter_map(result::Result::transpose).collect()
}

fn text(value: Value) -> Option<String> {
    match value {
        Value::Null => None,
        Value::String(text) => Some(text),
        value => Some(value.to_string()),
    }
}

fn escaped(bytes: &[u8]) -> String {
    let text = fmt::from_fn(|formatter| {
        bytes.iter().try_for_each(|&byte| match byte {
            b'A'..=b'Z' | b'a'..=b'z' | b'0'..=b'9' | b'-' | b'.' | b'_' | b'~' => {
                write!(formatter, "{}", char::from(byte))
            }
            _ => write!(formatter, "%{byte:02X}"),
        })
    });
    text.to_string()
}

fn essence(media_type: &str) -> String {
    media_type.split(';').next().unwrap_or_default().trim().to_ascii_lowercase()
}
