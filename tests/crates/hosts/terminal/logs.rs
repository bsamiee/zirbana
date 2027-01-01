use core::{future::ready, time::Duration};
use std::collections::VecDeque;
use std::io::{self, ErrorKind};
use std::sync::{Arc, nonpoison::Mutex};

use futures::stream::{self, BoxStream, StreamExt, TryStreamExt};
use jiff::Timestamp;
use rstest::rstest;
use zirbana_terminal::console::OutputStream::{self, Stderr, Stdout};
use zirbana_terminal::logs::{Line, Log, Opening, Selection};

// --- [TYPES] ---------------------------------------------------------------------------

type Records = Vec<Result<Line, ErrorKind>>;

#[derive(Default)]
struct Program {
    openings: VecDeque<Records>,
    asked: Arc<Mutex<Vec<(Opening, Selection)>>>,
}

impl Log for Program {
    type Error = io::Error;

    fn open(&mut self, opening: Opening, unread: Selection) -> impl Future<Output = io::Result<Option<BoxStream<'static, io::Result<Line>>>>> + Send {
        self.asked.lock().push((opening, unread));
        let records = self.openings.pop_front().map(|records| records.into_iter().map(|record| record.map_err(io::Error::from)));
        ready(Ok(records.map(|records| stream::iter(records).boxed())))
    }

    fn is_lost(&self, failure: &io::Error) -> bool { failure.kind() == ErrorKind::ConnectionReset }
}

// --- [OPERATIONS] ----------------------------------------------------------------------

async fn read(selection: Selection, openings: impl IntoIterator<Item = Records>) -> (io::Result<Vec<String>>, Vec<(Opening, Selection)>) {
    let program = Program { openings: openings.into_iter().collect(), ..Program::default() };
    let asked = Arc::clone(&program.asked);
    let lines = selection.read(program).map_ok(|line| line.text()).try_collect().await;
    let asked = asked.lock().clone();
    (lines, asked)
}

// --- [FIXTURES] ------------------------------------------------------------------------

const fn at(second: i64) -> Timestamp {
    const SECOND: i64 = 1_766_991_600;
    Timestamp::constant(SECOND + second, 0)
}

fn record(second: i64, stream: OutputStream, text: &str) -> Line { Line { at: at(second), stream, bytes: text.as_bytes().to_vec() } }
fn cut(lines: Vec<Line>, failure: Option<ErrorKind>) -> Records { lines.into_iter().map(Ok).chain(failure.map(Err)).collect() }

// --- [TESTS] ---------------------------------------------------------------------------

#[tokio::test(start_paused = true)]
async fn a_log_goes_on_behind_the_last_record_it_gave_after_a_loss_and_after_a_restart() -> io::Result<()> {
    let first = vec![record(1, Stdout, "ready\n"), record(2, Stdout, "first half, "), record(3, Stderr, "a warning\n")];
    let parts = vec![record(2, Stdout, "second half\n"), record(3, Stdout, "beside the warning\n")];
    let second = [first.clone(), parts].concat();
    let third = [second.clone(), vec![record(3, Stdout, "at the same time\n"), record(9, Stdout, "without an end")]].concat();
    let (lines, asked) = read(Selection { tail: Some(9), follow: true, .. }, [cut(first, Some(ErrorKind::ConnectionReset)), cut(second, None), cut(third, None)]).await;
    assert_eq!(lines?, ["ready", "a warning", "first half, second half", "beside the warning", "at the same time", "without an end"]);
    let later = |second| Selection { since: Some(at(second)), follow: true, .. };
    assert_eq!(asked, [(Opening::First, Selection { tail: Some(9), follow: true, .. }), (Opening::Lost, later(3)), (Opening::Ended, later(3)), (Opening::Ended, later(9))]);
    Ok(())
}

#[rstest]
#[case::since(Selection { since: Some(at(2)), .. }, &["two", "three"])]
#[case::until(Selection { until: Some(at(2)), .. }, &["one", "two"])]
#[case::until_a_time_that_is_over(Selection { until: Some(at(2)), follow: true, .. }, &["one", "two"])]
#[tokio::test(start_paused = true)]
async fn a_selection_has_the_records_between_its_times(#[case] selection: Selection, #[case] expected: &[&str]) -> io::Result<()> {
    let printed = ["one", "two", "three"].into_iter().zip(1..).map(|(text, second)| record(second, Stdout, &format!("{text}\n"))).collect();
    assert_eq!(read(selection, [cut(printed, None)]).await.0?, expected);
    Ok(())
}

#[rstest]
#[case::until_its_time(Selection { until: Some(at(2)), .. }, &["one", "first half, second half"])]
#[case::since_what_came_between(Selection { since: Some(at(3)), .. }, &["between", "last"])]
#[case::between_both(Selection { since: Some(at(2)), until: Some(at(3)), .. }, &["between", "first half, second half"])]
#[tokio::test(start_paused = true)]
async fn a_selection_has_a_line_in_parts_whole_or_not_at_all(#[case] selection: Selection, #[case] expected: &[&str]) -> io::Result<()> {
    let printed = vec![record(1, Stdout, "one\n"), record(2, Stdout, "first half, "), record(3, Stderr, "between\n"), record(2, Stdout, "second half\n"), record(4, Stdout, "last\n")];
    for sent in 0..=printed.len() {
        let lost = cut(printed.iter().take(sent).cloned().collect(), Some(ErrorKind::ConnectionReset));
        assert_eq!(read(selection, [lost, cut(printed.clone(), None)]).await.0?, expected, "lost after {sent} records");
    }
    Ok(())
}

#[tokio::test(start_paused = true)]
async fn a_log_that_prints_nothing_more_ends_at_its_time() {
    struct Silent;

    impl Log for Silent {
        type Error = io::Error;

        async fn open(&mut self, _: Opening, _: Selection) -> io::Result<Option<BoxStream<'static, io::Result<Line>>>> { Ok(Some(stream::pending().boxed())) }

        fn is_lost(&self, _: &io::Error) -> bool { false }
    }

    let selection = Selection { until: Some(Timestamp::now() + Duration::from_secs(60)), follow: true, .. };
    assert_eq!(selection.read(Silent).count().await, 0);
}

#[tokio::test]
async fn a_failure_that_is_no_loss_ends_a_log() {
    let (lines, asked) = read(Selection { follow: true, .. }, [cut(vec![record(1, Stdout, "ready\n")], Some(ErrorKind::PermissionDenied)), Vec::new()]).await;
    assert_eq!((lines.map_err(|failure| failure.kind()), asked.len()), (Err(ErrorKind::PermissionDenied), 1));
}
