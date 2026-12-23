use core::num::NonZero;
use std::io;

use tokio::io::AsyncWriteExt;
use zirbana_terminal::capture::{Capture, Contents};

// --- [FIXTURES] ------------------------------------------------------------------------

async fn captured(limit: usize, writes: &[&str]) -> io::Result<Contents> {
    let mut capture = Capture::new(NonZero::new(limit).ok_or(io::ErrorKind::InvalidInput)?);
    for text in writes {
        capture.write_all(text.as_bytes()).await?;
    }
    Ok(capture.finish())
}

// --- [TESTS] ---------------------------------------------------------------------------

#[tokio::test]
async fn long_output_keeps_whole_characters_of_both_ends() -> io::Result<()> {
    assert_eq!(captured(4, &["abcd", "efgh"]).await?, Contents::Whole(b"abcdefgh".to_vec()));
    assert_eq!(captured(4, &["abcé", "middle", "éxyz"]).await?, Contents::Ends { first: "abc".to_owned(), last: "xyz".to_owned(), omitted: 10 });
    Ok(())
}
