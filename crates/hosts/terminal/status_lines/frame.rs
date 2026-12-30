use core::num::NonZero;
use std::borrow::Cow;

use jiff::{SignedDuration, Timestamp};
use rustix::termios::Winsize;
use unicode_truncate::{Alignment, UnicodeTruncateStr};
use unicode_width::UnicodeWidthStr;

use super::Status;

// --- [TYPES] ---------------------------------------------------------------------------

#[derive(Debug, Default, PartialEq, Eq)]
pub(super) struct Frame {
    size: (usize, usize),
    pub(super) rows: Vec<String>,
}

impl Frame {
    pub(super) fn new(lines: &[Status<String, String>], window: Option<Winsize>, now: Timestamp) -> Self {
        const GAP: usize = 2;
        let known = |cells: Option<u16>, usual: u16| usize::from(cells.and_then(NonZero::new).map_or(usual, NonZero::get));
        let size @ (height, width) = (known(window.map(|window| window.ws_row), 24), known(window.map(|window| window.ws_col), 80));
        let limit = height.saturating_sub(1).max(1);
        let (shown, hidden) = lines.split_at(match lines.len() {
            count if count > limit => limit - 1,
            count => count,
        });
        let column = shown.iter().map(|line| line.subject.width()).max().unwrap_or_default().min(width / 2);
        let rows = shown.iter().map(|Status { subject, step, amount, since }| {
            let elapsed = SignedDuration::from_secs(now.duration_since(*since).as_secs().max(0));
            let extent = match amount {
                Some(amount) => format!("{amount}{:GAP$}{elapsed:#}", ""),
                None => format!("{elapsed:#}"),
            };
            let subject = fitted(subject, column);
            let step = fitted(step, width.saturating_sub(column + extent.width() + 2 * GAP));
            fitted(&format!("{}{:GAP$}{step}{:GAP$}{extent}", subject.unicode_pad(column, Alignment::Left, false), "", ""), width).into_owned()
        });
        let rest = (!hidden.is_empty()).then(|| fitted(&format!("… {} more", hidden.len()), width).into_owned());
        Self { size: lines.first().map_or_default(|_| size), rows: rows.chain(rest).collect() }
    }

    pub(super) fn drawing(&self) -> String {
        let above = match self.rows.len() {
            0 => return String::new(),
            1 => String::new(),
            count => format!("\x1b[{}A", count - 1),
        };
        format!("\x1b[?7l{}\r{above}\x1b[?7h", self.rows.join("\n"))
    }
}

// --- [OPERATIONS] ----------------------------------------------------------------------

fn fitted(text: &str, width: usize) -> Cow<'_, str> {
    match text.width() {
        whole if whole <= width => text.into(),
        _ => format!("{}{:.width$}", text.unicode_truncate(width.saturating_sub(1)).0, "…").into(),
    }
}
