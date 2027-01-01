use core::time::Duration;

use http::StatusCode;
use http::header::{ACCEPT, HeaderName, HeaderValue, LINK};
use jiff::Timestamp;
use parse_net::{Links, parse_link};
use serde::Deserialize;
use zirbana_accounts::http::{Client, Protocol, Response, parse};
use zirbana_accounts::{Answer, Limits, Provider, ProviderError, Status};

// --- [VALUES] --------------------------------------------------------------------------

const PROVIDER: Provider = Provider::Github;
const UNNAMED_PAUSE: Duration = Duration::from_mins(1);

// --- [OPERATIONS] ----------------------------------------------------------------------

pub(super) fn connect(client: Client) -> Client {
    const VERSION: [(HeaderName, HeaderValue); 2] =
        [(ACCEPT, HeaderValue::from_static("application/vnd.github+json")), (HeaderName::from_static("x-github-api-version"), HeaderValue::from_static("2026-03-10"))];
    let limits = Limits { throttling: UNNAMED_PAUSE.saturating_sub(Duration::from_secs(1)), .. };
    client.with_headers(VERSION.into_iter().collect()).with_protocol(Protocol { open, page_size: Some(("per_page", "100")), limits, sends_nulls: true })
}

fn open(response: Response) -> Result<Response, ProviderError> {
    (!matches!(response.status, StatusCode::ACCEPTED | StatusCode::PARTIAL_CONTENT)).ok_or_else(|| ProviderError::incomplete(PROVIDER, &response.call))?;
    let response = response.accepted_or(refusal)?;
    Ok(Response { next: following(&response)?, ..response })
}

fn following(response: &Response) -> Result<Option<String>, ProviderError> {
    const OPERATION: &str = "read the link to the next page";
    let links = response.headers.get_all(LINK).iter().map(|header| parse_link(header.as_bytes())).collect::<Result<Vec<_>, _>>().map_err(ProviderError::sdk(PROVIDER, OPERATION))?;
    let next = links.iter().flat_map(Links::iter).find(|link| link.has_rel("next"));
    next.map(|link| str::from_utf8(link.target()).map(str::to_owned)).transpose().map_err(ProviderError::sdk(PROVIDER, OPERATION))
}

fn refusal(response: &Response) -> Answer {
    let number = |name: &str| response.headers.get(name)?.to_str().ok()?.parse::<i64>().ok();
    let spent = || number("x-ratelimit-remaining").filter(|left| *left == 0).and_then(|_| Timestamp::from_second(number("x-ratelimit-reset")?).ok());
    let reset = || spent().map(|reset| Duration::try_from(reset.duration_since(Timestamp::now())).unwrap_or_default());
    let refusal = response.answer();
    let is_limit = refusal.status == Status::Throttled || refusal.status == Status::Forbidden && exceeds_secondary_limit(response);
    let after = refusal.after.or_else(reset).or(is_limit.then_some(UNNAMED_PAUSE));
    match refusal.status {
        Status::Forbidden | Status::Throttled if after.is_some() => Answer { status: Status::Throttled, after, ..refusal },
        _ => refusal,
    }
}

fn exceeds_secondary_limit(response: &Response) -> bool {
    #[derive(Deserialize)]
    struct Refusal {
        documentation_url: String,
    }
    parse::<Refusal>(&response.body).is_ok_and(|refusal| refusal.documentation_url.ends_with("secondary-rate-limits"))
}
