use core::ops::ControlFlow;

use futures::future::OptionFuture;
use jiff::Timestamp;
use tokio::time::sleep;

use crate::claim::Attempt;
use crate::errors::StateFailure;
use crate::head::{Clearing, Head, Stage};
use crate::lease::{Term, left, since};
use crate::object::Revision;
use crate::partition::{HEAD, OBJECTS, Partition};

// --- [OPERATIONS] ----------------------------------------------------------------------

impl Partition {
    pub(crate) async fn change<R, E: From<StateFailure>>(&self, mut derive: impl AsyncFnMut(Option<Head>) -> Result<Revision<Head, R>, E>) -> Result<R, E> {
        let object = self.head();
        let changing = object.revise(async |found: Option<(Timestamp, Head)>| {
            let cleared = found.as_ref().filter(|(_, head)| head.clearing.is_some()).cloned();
            let next = derive(found.map(|(_, head)| head).filter(|head| !head.is_removed())).await?;
            let begins = matches!(&next, Revision::Replace(head, _) | Revision::Continue(head) if head.clearing.is_none());
            let waiting = cleared.filter(|_| begins).map(async |(modified, head)| self.wait_for_clearing(modified, &head).await);
            Ok(OptionFuture::from(waiting).await.flatten().map_or(next, Revision::Continue))
        });
        changing.await
    }

    pub(crate) async fn erase(&self, is_spent: impl AsyncFn(&Head) -> Result<bool, StateFailure>) -> Result<bool, StateFailure> {
        let (object, attempt, mut is_marked) = (self.head(), Attempt::new(self, &[]), false);
        loop {
            let marking = object.revise(async |found: Option<(Timestamp, Head)>| {
                let Some((modified, head)) = found.filter(|(_, head)| !is_marked || head.is_removed()) else { return Ok(Revision::Keep(ControlFlow::Break(true))) };
                if !is_marked && !is_spent(&head).await? {
                    return Ok(Revision::Keep(ControlFlow::Break(false)));
                }
                if let Some(dated) = self.wait_for_clearing(modified, &head).await {
                    return Ok(Revision::Continue(dated));
                }
                let (term, clearing) = self.clearing();
                let mark = Head { lineage: head.lineage.clone(), stage: Stage::Removed, clearing, .. };
                Ok::<_, StateFailure>(Revision::Replace(mark, ControlFlow::Continue((term, head))))
            });
            let (term, former) = match marking.await? {
                ControlFlow::Continue(marked) => marked,
                ControlFlow::Break(is_gone) => break Ok(is_gone),
            };
            is_marked = true;
            let clearing = async {
                let unused = attempt.unused(&former, None, self.list(&OBJECTS).await?).await;
                self.remove_all(unused).await?;
                Ok::<_, StateFailure>(self.store.remove(&self.folder(HEAD)).await?)
            };
            if let Some(cleared) = term.during(clearing).await {
                break cleared.map(|()| true);
            }
        }
    }

    pub(crate) fn clearing(&self) -> (Term, Option<Clearing>) { (Term::new(self.lease / 2), Some(Clearing { began: None, lasts: self.lease })) }

    async fn wait_for_clearing(&self, modified: Timestamp, head: &Head) -> Option<Head> {
        let Clearing { began, lasts } = head.clearing?;
        let Some(began) = began else { return Some(Head { clearing: Some(Clearing { began: Some(modified), lasts }), ..head.clone() }) };
        if let Some(left) = left(lasts, since(began, modified)) {
            tracing::warn!(partition = %self, ?left, "waits before this partition begins again, as a program may still clear what it held");
            sleep(left).await;
        }
        None
    }
}
