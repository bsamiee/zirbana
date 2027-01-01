use core::error;
use std::sync::Arc;

use google_cloud_gax::error::Error;
use google_cloud_gax::retry_policy::{Aip194Strict, RetryPolicy};
use google_cloud_gax::retry_throttler::{AdaptiveThrottler, RetryThrottler};
use google_cloud_gax::{retry_result::RetryResult, retry_state::RetryState};

use super::{PROVIDER, status};
use crate::errors::{ProviderError, Status, causes, is_unconnected};
use crate::http::{reachability, record_reachable, record_unreachable};
use crate::polling::Limits;

// --- [TYPES] ---------------------------------------------------------------------------

#[derive(Debug)]
pub(super) struct ReachabilityRetry {
    pub(super) host: Arc<str>,
    pub(super) credential_key: Arc<str>,
}

impl RetryPolicy for ReachabilityRetry {
    fn on_error(&self, state: &RetryState, error: Error) -> RetryResult {
        let host = if error.is_authentication() { &self.credential_key } else { &self.host };
        let is_throttled = status(&error) == Some(Status::Throttled);
        let is_unsent = error.is_connect() || ProviderError::shared(&error).is_some() || causes(&error).any(is_unconnected);
        let is_silent = || error.is_timeout() || causes(&error).filter_map(<dyn error::Error>::downcast_ref).any(reqwest::Error::is_request);
        let is_unanswered = is_unsent || state.idempotent && is_silent();
        if error.http_status_code().is_some() || error.status().is_some() {
            record_reachable(host);
        }
        match (reachability(host), if is_throttled { RetryResult::Continue(error) } else { Aip194Strict.on_error(state, error) }) {
            (Some(Ok(())), flow) => flow,
            (_, flow) if !is_unanswered => flow,
            (None, RetryResult::Continue(unanswered)) if usize::try_from(state.attempt_count).is_ok_and(|attempts| attempts <= Limits::default().repeats) => RetryResult::Continue(unanswered),
            (_, RetryResult::Continue(unanswered) | RetryResult::Exhausted(unanswered) | RetryResult::Permanent(unanswered)) => {
                let failure = record_unreachable(PROVIDER, host, ProviderError::sdk(PROVIDER, "connect")(unanswered));
                RetryResult::Permanent(if is_unsent { Error::connect(failure) } else { Error::timeout(failure) })
            }
        }
    }
}

#[derive(Debug)]
pub(super) struct ReachabilityThrottler {
    pub(super) host: Arc<str>,
    pub(super) throttler: AdaptiveThrottler,
}

impl RetryThrottler for ReachabilityThrottler {
    fn throttle_retry_attempt(&self) -> bool { self.throttler.throttle_retry_attempt() }
    fn on_retry_failure(&mut self, flow: &RetryResult) { self.throttler.on_retry_failure(flow); }

    fn on_success(&mut self) {
        record_reachable(&self.host);
        self.throttler.on_success();
    }
}
