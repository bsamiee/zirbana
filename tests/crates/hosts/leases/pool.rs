use core::assert_matches;
use core::cell::{Cell, RefCell};
use core::error::Error;
use core::future::ready;
use core::time::Duration;
use std::collections::{BTreeMap, BTreeSet};
use std::io::{self, ErrorKind};

use tokio::sync::Semaphore;
use tokio::time::{sleep, timeout};
use zirbana_leases::pool::{Drain, Member, Occupancy, Pool, Shared, State};

// --- [VALUES] --------------------------------------------------------------------------

const GRACE: Duration = Duration::from_secs(10);

// --- [TYPES] ---------------------------------------------------------------------------

struct Folders {
    contents: RefCell<BTreeMap<&'static str, u32>> = RefCell::new(BTreeMap::new()),
    opened: Cell<u32> = Cell::new(0),
    closings: Semaphore = Semaphore::const_new(0),
    refusal: Cell<Option<ErrorKind>> = Cell::new(None),
    broken: Cell<Option<u32>> = Cell::new(None),
    closed: RefCell<Vec<Option<u32>>> = RefCell::new(Vec::new()),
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

    async fn close(&self, name: &&'static str, number: Option<&u32>) -> io::Result<()> {
        self.closings.acquire().await.map_err(io::Error::other)?.forget();
        self.closed.borrow_mut().push(number.copied());
        self.reach()?;
        self.contents.borrow_mut().remove(name);
        Ok(())
    }
}

// --- [OPERATIONS] ----------------------------------------------------------------------

async fn join<'pool, 'folders>(pool: &'pool Pool<&'folders Folders>, name: &'static str) -> io::Result<Member<'pool, &'folders Folders>> {
    pool.join(name, async || pool.shared().open(name).await).await
}

fn is_empty(pool: &Pool<&Folders>) -> bool { pool.shared().contents.borrow().is_empty() && pool.status().is_empty() }

async fn while_expiring<T>(pool: &Pool<&Folders>, work: impl Future<Output = T>) -> T {
    tokio::select! {
        biased;
        done = work => done,
        never = pool.expire() => never,
    }
}

// --- [FIXTURES] ------------------------------------------------------------------------

fn open_for_one() -> BTreeMap<&'static str, Occupancy> { BTreeMap::from([("notes", Occupancy { members: 1, state: State::Open })]) }

// --- [TESTS] ---------------------------------------------------------------------------

#[tokio::test(start_paused = true)]
async fn a_resource_closes_a_grace_period_after_its_last_member_or_as_that_one_leaves() -> Result<(), Box<dyn Error>> {
    let folders = Folders { closings: Semaphore::new(Semaphore::MAX_PERMITS), .. };
    let pool = Pool::new(&folders, GRACE);
    while_expiring(&pool, async {
        let (first, second, third) = tokio::join!(join(&pool, "notes"), join(&pool, "notes"), join(&pool, "notes"));
        let (first, second, third) = (first?, second?, third?);
        assert_eq!([*first, *second, *third], [0; 3], "one opening for all");
        first.leave().await?;
        drop(second);
        sleep(GRACE * 2).await;
        assert_eq!((folders.contents.borrow().clone(), pool.status()), (BTreeMap::from([("notes", 0)]), open_for_one()), "a member is left");
        drop(third);
        sleep(GRACE / 2).await;
        assert_eq!(*join(&pool, "notes").await?, 0, "joined within the grace period");
        sleep(GRACE * 3 / 4).await;
        assert!(!is_empty(&pool), "the grace period of the member before the latest is over");
        sleep(GRACE * 2).await;
        assert!(is_empty(&pool), "nobody is left");
        let last = join(&pool, "notes").await?;
        assert_eq!(*last, 1);
        last.leave().await?;
        assert!(is_empty(&pool), "the last member left and waited for the close");
        Ok(())
    })
    .await
}

#[tokio::test(start_paused = true)]
async fn whoever_waits_for_a_close_hears_that_it_failed() -> Result<(), Box<dyn Error>> {
    let folders = Folders { refusal: Cell::new(Some(ErrorKind::ResourceBusy)), .. };
    let pool = Pool::new(&folders, GRACE);
    while_expiring(&pool, async {
        drop(join(&pool, "notes").await?);
        sleep(GRACE * 2).await;
        assert_eq!(pool.status(), BTreeMap::from([("notes", Occupancy { members: 0, state: State::Changing })]));
        assert_matches!(timeout(GRACE, join(&pool, "notes")).await, Err(_), "the close still runs");
        folders.closings.add_permits(2);
        assert_matches!(join(&pool, "notes").await, Err(busy) if busy.kind() == ErrorKind::ResourceBusy);
        assert_matches!(pool.status().get("notes"), Some(Occupancy { members: 0, state: State::Unclosed(Some(_)) }));
        folders.refusal.set(None);
        folders.closings.add_permits(1);
        let last = join(&pool, "notes").await?;
        assert_eq!(*last, 1, "opened again after the close went through");
        folders.refusal.set(Some(ErrorKind::ResourceBusy));
        folders.closings.add_permits(1);
        assert_matches!(last.leave().await, Err(busy) if busy.kind() == ErrorKind::ResourceBusy);
        Ok(())
    })
    .await
}

#[tokio::test(start_paused = true)]
async fn a_close_that_failed_is_tried_again_though_nobody_joins() -> Result<(), Box<dyn Error>> {
    let folders = Folders { closings: Semaphore::new(Semaphore::MAX_PERMITS), refusal: Cell::new(Some(ErrorKind::ResourceBusy)), .. };
    let pool = Pool::new(&folders, GRACE);
    while_expiring(&pool, async {
        drop(join(&pool, "notes").await?);
        assert!(!pool.is_settled(), "a grace period runs");
        sleep(GRACE * 2).await;
        assert_matches!(pool.status().get("notes"), Some(Occupancy { members: 0, state: State::Unclosed(Some(_)) }));
        assert!(pool.is_settled(), "what cannot be closed keeps no server alive");
        folders.refusal.set(None);
        sleep(GRACE).await;
        assert!(is_empty(&pool));
        assert_eq!(folders.closed.take().into_iter().collect::<BTreeSet<_>>(), BTreeSet::from([Some(0)]), "each attempt gets what was opened");
        Ok(())
    })
    .await
}

#[tokio::test(start_paused = true)]
async fn a_resource_that_gives_no_answer_stays_with_its_members() -> Result<(), Box<dyn Error>> {
    let folders = Folders { .. };
    let pool = Pool::new(&folders, GRACE);
    let member = join(&pool, "notes").await?;
    folders.refusal.set(Some(ErrorKind::TimedOut));
    assert_matches!(timeout(GRACE, join(&pool, "notes")).await?, Err(unanswered) if unanswered.kind() == ErrorKind::TimedOut);
    assert_eq!(pool.status(), open_for_one());
    folders.refusal.set(None);
    assert_eq!(*join(&pool, "notes").await?, *member, "the same resource once it answers");
    Ok(())
}

#[tokio::test(start_paused = true)]
async fn what_an_abandoned_opening_left_is_closed_before_the_next() -> Result<(), Box<dyn Error>> {
    let folders = Folders { closings: Semaphore::new(1), .. };
    let pool = Pool::new(&folders, GRACE);
    assert_matches!(timeout(Duration::ZERO, join(&pool, "notes")).await, Err(_));
    assert_eq!(folders.contents.borrow().len(), 1, "the opening got as far as making the folder");
    assert_eq!(*join(&pool, "notes").await?, 0);
    assert_eq!(*folders.closed.borrow(), [None], "nobody knows what an abandoned opening made");
    Ok(())
}

#[tokio::test(start_paused = true)]
async fn a_member_who_finds_the_resource_broken_opens_another_for_all_who_follow() -> Result<(), Box<dyn Error>> {
    let folders = Folders { closings: Semaphore::new(2), .. };
    let pool = Pool::new(&folders, GRACE);
    let former = join(&pool, "notes").await?;
    folders.broken.set(Some(*former));
    let (next, last) = tokio::join!(join(&pool, "notes"), join(&pool, "notes"));
    let (next, last) = (next?, last?);
    assert_eq!([*former, *next, *last], [0, 1, 1]);
    drop((former, next));
    assert_eq!(pool.status(), open_for_one());
    Ok(())
}

#[tokio::test(start_paused = true)]
async fn draining_closes_what_is_open_and_keeps_what_does_not_close_for_the_next_time() -> Result<(), Box<dyn Error>> {
    let folders = Folders { closings: Semaphore::new(Semaphore::MAX_PERMITS), .. };
    let pool = Pool::new(&folders, GRACE);
    let (member, left) = (join(&pool, "notes").await?, join(&pool, "letters").await?);
    drop(left);
    folders.refusal.set(Some(ErrorKind::ResourceBusy));
    assert_eq!(pool.drain().await.iter().map(io::Error::kind).collect::<Vec<_>>(), [ErrorKind::ResourceBusy; 2]);
    folders.refusal.set(None);
    assert_eq!((pool.drain().await.len(), folders.contents.borrow().len()), (0, 0), "a second drain");
    let another = join(&pool, "notes").await?;
    drop(member);
    assert_eq!(pool.status(), open_for_one(), "a member from before the drain leaves the one after it alone");
    drop(another);
    Ok(())
}
