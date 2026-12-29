use core::pin::{Pin, pin};
use core::task::Poll;
use core::{error::Error, future::poll_fn, iter::repeat_n};
use std::io;

use futures::future::{FusedFuture, LocalBoxFuture, join_all, maybe_done, poll_immediate};
use proptest::collection::vec;
use proptest::prelude::{Strategy, any, prop_oneof};
use proptest::{sample::Index, test_runner::TestCaseError};
use tempfile::TempDir;
use tokio::runtime::Builder;

// --- [OPERATIONS] ----------------------------------------------------------------------

pub async fn abandoned<T>(polls: usize, work: impl Future<Output = T>) -> Option<T> {
    let (mut work, mut remaining) = (pin!(work), 0..polls);
    poll_fn(|context| match work.as_mut().poll(context) {
        Poll::Ready(output) => Poll::Ready(Some(output)),
        Poll::Pending if remaining.next().is_some() => Poll::Pending,
        Poll::Pending => Poll::Ready(None),
    })
    .await
}

pub async fn overtaken<First, Second>(polls: usize, first: impl Future<Output = First>, second: impl Future<Output = Second>) -> (First, Second, bool) {
    let mut first = pin!(first);
    let (early, second) = (abandoned(polls, first.as_mut()).await, second.await);
    match early {
        Some(output) => (output, second, true),
        None => (first.await, second, false),
    }
}

pub fn order() -> impl Strategy<Value = Vec<Index>> {
    let burst = (any::<Index>(), prop_oneof![1_usize..4, 1_usize..200]);
    vec(burst, 0..16).prop_map(|bursts| bursts.into_iter().flat_map(|(actor, polls)| repeat_n(actor, polls)).collect())
}

pub async fn interleaved<T>(order: &[Index], actors: impl IntoIterator<Item = LocalBoxFuture<'_, T>>) -> Vec<T> {
    let mut actors = actors.into_iter().map(maybe_done).collect::<Vec<_>>();
    for next in order {
        if poll_immediate(next.get_mut(&mut actors)).await.is_some() && actors.iter().all(FusedFuture::is_terminated) {
            break;
        }
    }
    join_all(&mut actors).await;
    actors.iter_mut().filter_map(|actor| Pin::new(actor).take_output()).collect()
}

// --- [FIXTURES] ------------------------------------------------------------------------

pub fn paused<T>(work: impl Future<Output = T>) -> io::Result<T> { Builder::new_current_thread().enable_time().start_paused(true).build().map(|runtime| runtime.block_on(work)) }

pub fn ran<T>(work: impl Future<Output = Result<T, Box<dyn Error + Send + Sync>>>) -> Result<T, TestCaseError> {
    Builder::new_current_thread().enable_all().build().map_err(Into::into).and_then(|runtime| runtime.block_on(work)).map_err(|error| TestCaseError::fail(error.to_string()))
}

pub fn unflushed() -> io::Result<TempDir> {
    cfg_select! {
        target_os = "linux" => TempDir::new_in("/dev/shm"),
        _ => TempDir::new(),
    }
}
