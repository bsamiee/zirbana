use core::result;

use reqwest::multipart::{Form, Part};
use serde::Serialize;

use super::Cause;
use super::http::{Request, Style, members};

// --- [OPERATIONS] ----------------------------------------------------------------------

impl Request<'_> {
    pub fn multipart<const FIELDS: usize>(self, is_required: bool, fields: [(&str, Option<&str>, Vec<Part>); FIELDS]) -> result::Result<Self, Cause> {
        let mut parts = fields.into_iter().flat_map(|(name, media_type, parts)| {
            let name = name.replace('"', "%22").replace('\r', "%0D").replace('\n', "%0A");
            parts.into_iter().map(move |part| (name.clone(), media_type, part))
        });
        let empty = || Form::new().percent_encode_noop();
        let form = parts.try_fold(is_required.then(empty), |form, (name, media_type, part)| {
            let part = match media_type {
                Some(media_type) => part.mime_str(media_type)?,
                None => part,
            };
            Ok::<_, Cause>(Some(form.unwrap_or_else(empty).part(name, part)))
        })?;
        self.optional(form, |request, form| Ok(request.with(|message| message.multipart(form))))
    }
}

pub fn texts(style: Style, value: &impl Serialize) -> result::Result<Vec<Part>, Cause> { Ok(members(style, value)?.into_iter().map(|(_, text)| Part::text(text)).collect()) }
