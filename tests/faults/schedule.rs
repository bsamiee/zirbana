use core::iter::repeat_n;
use core::pin::{Pin, pin};
use core::{future::poll_fn, task::Poll};

use futures::future::{FusedFuture, LocalBoxFuture, join_all, maybe_done, poll_immediate};
use proptest::arbitrary::Arbitrary;
use proptest::collection::vec;
use proptest::prelude::{BoxedStrategy, Strategy, any, prop_oneof};
use proptest::sample::Index;
use tokio::task::yield_now;

// --- [TYPES] ---------------------------------------------------------------------------

#[derive(Debug, Clone)]
pub struct Schedule(Vec<Index>);

impl Schedule {
    pub async fn run<T>(&self, programs: impl IntoIterator<Item = LocalBoxFuture<'_, T>>) -> Vec<T> {
        let mut programs = programs.into_iter().map(maybe_done).collect::<Vec<_>>();
        for next in &self.0 {
            if poll_immediate(next.get_mut(&mut programs)).await.is_some() && programs.iter().all(FusedFuture::is_terminated) {
                break;
            }
            yield_now().await;
        }
        join_all(&mut programs).await;
        programs.iter_mut().filter_map(|program| Pin::new(program).take_output()).collect()
    }
}

impl Arbitrary for Schedule {
    type Parameters = ();
    type Strategy = BoxedStrategy<Self>;

    fn arbitrary_with((): ()) -> Self::Strategy {
        let burst = (any::<Index>(), prop_oneof![1_usize..4, 1_usize..200]);
        vec(burst, 0..16).prop_map(|bursts| Self(bursts.into_iter().flat_map(|(program, polls)| repeat_n(program, polls)).collect())).boxed()
    }
}

// --- [OPERATIONS] ----------------------------------------------------------------------

pub async fn cancel_after<T>(polls: usize, work: impl Future<Output = T>) -> Option<T> {
    let (mut work, mut remaining) = (pin!(work), 0..polls);
    poll_fn(|context| match work.as_mut().poll(context) {
        Poll::Ready(output) => Poll::Ready(Some(output)),
        Poll::Pending if remaining.next().is_some() => Poll::Pending,
        Poll::Pending => Poll::Ready(None),
    })
    .await
}
