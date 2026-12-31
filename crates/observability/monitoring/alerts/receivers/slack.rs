use itertools::Itertools;
use serde::Serialize;

use super::Notification;

// --- [TYPES] ---------------------------------------------------------------------------

#[derive(Serialize)]
pub(super) struct Message {
    text: String,
    blocks: Vec<Section>,
}

#[derive(Serialize)]
#[serde(tag = "type", rename = "section")]
struct Section {
    text: PlainText,
}

#[derive(Serialize)]
#[serde(tag = "type", rename = "plain_text")]
struct PlainText {
    text: String,
    emoji: bool,
}

impl From<&Notification> for Message {
    fn from(notification: &Notification) -> Self {
        const SECTION_LIMIT: usize = 3_000;
        const MESSAGE_LIMIT: usize = 50;
        let summary = notification.summary().to_string().chars().take(SECTION_LIMIT).collect::<String>();
        let sections =
            notification.message(MESSAGE_LIMIT * SECTION_LIMIT).chars().chunks(SECTION_LIMIT).into_iter().map(|part| Section { text: PlainText { text: part.collect(), emoji: false } }).collect();
        Self { text: summary.replace('&', "&amp;").replace('<', "&lt;").replace('>', "&gt;"), blocks: sections }
    }
}
