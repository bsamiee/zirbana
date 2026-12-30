use core::assert_matches;
use core::cell::{Cell, RefCell};
use core::error::Error;
use core::future::ready;
use core::time::Duration;
use std::collections::BTreeMap;
use std::io::{self, ErrorKind};

use tokio::sync::Semaphore;
use tokio::time::{sleep, timeout};
use zirbana_leases::pool::{Drain, Occupancy, Pool, Shared, State};

// --- [FIXTURES] ------------------------------------------------------------------------

const GRACE: Duration = Duration::from_secs(10);

struct Folders {
    contents: RefCell<BTreeMap<&'static str, u32>> = RefCell::new(BTreeMap::new()),
    opened: Cell<u32> = Cell::new(0),
    closings: Semaphore = Semaphore::const_new(0),
    refusal: Cell<Option<ErrorKind>> = Cell::new(None),
    broken: Cell<Option<u32>> = Cell::new(None),
}

impl Folders {
    async fn open(&self, name: &'static str) -> io::Result<u32> {
        let number = self.opened.get();
        self.contents.borrow_mut().try_insert(name, number).map_err(|_| ErrorKind::AlreadyExists)?;
        sleep(Duration::from_millis(1)).await;
        self.opened.set(number + 1);
        Ok(number)
    }

    fn reach(&self) -> io::Result<()> { self.refusal.get().map_or(Ok(()), |kind| Err(kind.into())) }
}

impl Shared for &'_ Folders {
    type Key = &'static str;
    type Value = u32;
    type Error = io::Error;

    fn recycle(&self, number: &u32) -> impl Future<Output = io::Result<Option<u32>>> { ready(self.reach().map(|()| (self.broken.get() != Some(*number)).then_some(*number))) }

    async fn close(&self, name: &&'static str) -> io::Result<()> {
        self.closings.acquire().await.map_err(io::Error::other)?.forget();
        self.reach()?;
        self.contents.borrow_mut().remove(name);
        Ok(())
    }
}

async fn while_expiring<T>(pool: &Pool<&Folders>, work: impl Future<Output = T>) -> T {
    tokio::select! {
        biased;
        done = work => done,
        never = pool.expire() => never,
    }
}

// --- [TESTS] ---------------------------------------------------------------------------

#[tokio::test(start_paused = true)]
async fn members_share_what_the_first_opened_until_a_grace_period_after_the_last() -> Result<(), Box<dyn Error>> {
    let folders = Folders { closings: Semaphore::new(Semaphore::MAX_PERMITS), .. };
    let pool = Pool::new(&folders, GRACE);
    while_expiring(&pool, async {
        let join = || pool.join("notes", async || folders.open("notes").await);
        let (first, second, third) = tokio::join!(join(), join(), join());
        let (first, second, third) = (first?, second?, third?);
        assert_eq!([*first, *second, *third], [0; 3], "one opening for all");
        drop((first, second));
        sleep(GRACE * 2).await;
        assert_eq!(*folders.contents.borrow(), BTreeMap::from([("notes", 0)]), "a member is left");
        drop(third);
        sleep(GRACE / 2).await;
        assert_eq!(*join().await?, 0, "joined within the grace period");
        sleep(GRACE * 2).await;
        assert!(folders.contents.borrow().is_empty() && pool.status().is_empty(), "nobody is left");
        assert_eq!(*join().await?, 1);
        Ok(())
    })
    .await
}

#[tokio::test(start_paused = true)]
async fn the_last_member_to_leave_closes_the_resource_at_once() -> Result<(), Box<dyn Error>> {
    let folders = Folders { closings: Semaphore::new(1), .. };
    let pool = Pool::new(&folders, GRACE);
    let join = || pool.join("notes", async || folders.open("notes").await);
    let (first, last) = tokio::join!(join(), join());
    first?.leave().await?;
    assert_eq!(pool.status(), BTreeMap::from([("notes", Occupancy { members: 1, state: State::Open })]));
    last?.leave().await?;
    assert!(folders.contents.borrow().is_empty() && pool.status().is_empty());
    Ok(())
}

#[tokio::test(start_paused = true)]
async fn joining_during_a_close_waits_for_it_and_reports_that_it_failed() -> Result<(), Box<dyn Error>> {
    let folders = Folders { refusal: Cell::new(Some(ErrorKind::ResourceBusy)), .. };
    let pool = Pool::new(&folders, GRACE);
    while_expiring(&pool, async {
        let join = || pool.join("notes", async || folders.open("notes").await);
        drop(join().await?);
        sleep(GRACE * 2).await;
        assert_eq!(pool.status(), BTreeMap::from([("notes", Occupancy { members: 0, state: State::Changing })]));
        assert_matches!(timeout(GRACE, join()).await, Err(_), "the close still runs");
        folders.closings.add_permits(2);
        assert_matches!(join().await, Err(busy) if busy.kind() == ErrorKind::ResourceBusy);
        assert_matches!(pool.status().get("notes"), Some(Occupancy { members: 0, state: State::Unclosed(Some(_)) }));
        folders.refusal.set(None);
        folders.closings.add_permits(1);
        assert_eq!(*join().await?, 1, "opened again after the close went through");
        Ok(())
    })
    .await
}

#[tokio::test(start_paused = true)]
async fn a_close_that_failed_is_tried_again_though_nobody_joins() -> Result<(), Box<dyn Error>> {
    let folders = Folders { closings: Semaphore::new(Semaphore::MAX_PERMITS), refusal: Cell::new(Some(ErrorKind::ResourceBusy)), .. };
    let pool = Pool::new(&folders, GRACE);
    while_expiring(&pool, async {
        drop(pool.join("notes", async || folders.open("notes").await).await?);
        assert!(!pool.is_settled(), "a grace period runs");
        sleep(GRACE * 2).await;
        assert_matches!(pool.status().get("notes"), Some(Occupancy { members: 0, state: State::Unclosed(Some(_)) }));
        assert!(pool.is_settled(), "what cannot be closed keeps no server alive");
        folders.refusal.set(None);
        sleep(GRACE).await;
        assert!(folders.contents.borrow().is_empty() && pool.status().is_empty());
        Ok(())
    })
    .await
}

#[tokio::test(start_paused = true)]
async fn a_resource_that_gives_no_answer_stays_with_its_members() -> Result<(), Box<dyn Error>> {
    let folders = Folders { .. };
    let pool = Pool::new(&folders, GRACE);
    let join = || pool.join("notes", async || folders.open("notes").await);
    let member = join().await?;
    folders.refusal.set(Some(ErrorKind::TimedOut));
    assert_matches!(timeout(GRACE, join()).await?, Err(unanswered) if unanswered.kind() == ErrorKind::TimedOut);
    assert_eq!(pool.status(), BTreeMap::from([("notes", Occupancy { members: 1, state: State::Open })]));
    folders.refusal.set(None);
    assert_eq!(*join().await?, *member, "the same resource once it answers");
    Ok(())
}

#[tokio::test(start_paused = true)]
async fn what_an_abandoned_opening_left_is_closed_before_the_next() -> Result<(), Box<dyn Error>> {
    let folders = Folders { closings: Semaphore::new(1), .. };
    let pool = Pool::new(&folders, GRACE);
    let join = || pool.join("notes", async || folders.open("notes").await);
    assert_matches!(timeout(Duration::ZERO, join()).await, Err(_));
    assert_eq!(folders.contents.borrow().len(), 1, "the opening got as far as making the folder");
    assert_eq!(*join().await?, 0);
    assert_eq!(folders.closings.available_permits(), 0);
    Ok(())
}

#[tokio::test(start_paused = true)]
async fn a_member_who_finds_the_resource_broken_opens_another_for_all_who_follow() -> Result<(), Box<dyn Error>> {
    let folders = Folders { closings: Semaphore::new(2), .. };
    let pool = Pool::new(&folders, GRACE);
    let join = || pool.join("notes", async || folders.open("notes").await);
    let former = join().await?;
    folders.broken.set(Some(*former));
    let (next, last) = tokio::join!(join(), join());
    let (next, last) = (next?, last?);
    assert_eq!([*former, *next, *last], [0, 1, 1]);
    drop((former, next));
    assert_eq!(pool.status(), BTreeMap::from([("notes", Occupancy { members: 1, state: State::Open })]));
    Ok(())
}

#[tokio::test(start_paused = true)]
async fn draining_closes_what_is_open_and_keeps_what_does_not_close_for_the_next_time() -> Result<(), Box<dyn Error>> {
    let folders = Folders { closings: Semaphore::new(Semaphore::MAX_PERMITS), .. };
    let pool = Pool::new(&folders, GRACE);
    let (member, left) = (pool.join("notes", async || folders.open("notes").await).await?, pool.join("letters", async || folders.open("letters").await).await?);
    drop(left);
    folders.refusal.set(Some(ErrorKind::ResourceBusy));
    assert_eq!(pool.drain().await.iter().map(io::Error::kind).collect::<Vec<_>>(), [ErrorKind::ResourceBusy; 2]);
    folders.refusal.set(None);
    assert_eq!((pool.drain().await.len(), folders.contents.borrow().len()), (0, 0), "a second drain");
    let another = pool.join("notes", async || folders.open("notes").await).await?;
    drop(member);
    assert_eq!(pool.status(), BTreeMap::from([("notes", Occupancy { members: 1, state: State::Open })]), "a member from before the drain leaves the one after it alone");
    drop(another);
    Ok(())
}
