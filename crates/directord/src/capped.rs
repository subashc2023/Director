//! One reader for a response body held to a size cap, for every module that reads one.

use axum::body::Bytes;

use crate::chat_completions::{ChatError, Incoming};

/// A body that arrives in pieces: a `reqwest::Response`, or what a model endpoint's `Incoming`
/// gives.
pub(crate) trait Chunks {
    type Error;
    /// The body's length, when the response announced it.
    fn content_length(&self) -> Option<u64>;
    /// The next piece; `None` once it has all arrived.
    async fn chunk(&mut self) -> Result<Option<Bytes>, Self::Error>;
}

impl Chunks for reqwest::Response {
    type Error = reqwest::Error;

    fn content_length(&self) -> Option<u64> {
        reqwest::Response::content_length(self)
    }

    async fn chunk(&mut self) -> Result<Option<Bytes>, reqwest::Error> {
        reqwest::Response::chunk(self).await
    }
}

impl<T: Incoming> Chunks for T {
    type Error = ChatError;

    fn content_length(&self) -> Option<u64> {
        Incoming::content_length(self)
    }

    async fn chunk(&mut self) -> Result<Option<Bytes>, ChatError> {
        Incoming::chunk(self).await
    }
}

/// What to do with a body longer than the cap.
#[derive(Clone, Copy)]
pub(crate) enum Over {
    /// Stop at once, before reading anything if the length was announced over the cap. The bytes
    /// returned are then not the body, only what was read.
    Refuse,
    /// Keep the first `max` bytes and stop.
    Truncate,
}

/// The body of `body`, up to `max` bytes, and whether it was longer. The caller words a cut body
/// in its own error type (`Refuse`) or keeps what was read (`Truncate`).
pub(crate) async fn read_capped<B: Chunks>(
    body: &mut B,
    max: usize,
    over: Over,
) -> Result<(Vec<u8>, bool), B::Error> {
    let mut bytes = Vec::new();
    if matches!(over, Over::Refuse) && body.content_length().is_some_and(|len| len > max as u64) {
        return Ok((bytes, true));
    }
    while let Some(chunk) = body.chunk().await? {
        let room = max - bytes.len();
        if chunk.len() > room {
            if matches!(over, Over::Truncate) {
                bytes.extend_from_slice(&chunk[..room]);
            }
            return Ok((bytes, true));
        }
        bytes.extend_from_slice(&chunk);
    }
    Ok((bytes, false))
}

#[cfg(test)]
mod tests {
    use std::time::Duration;

    use super::*;

    /// A body of fixed pieces, announcing `length` if given.
    struct Pieces {
        left: Vec<&'static [u8]>,
        length: Option<u64>,
        pulled: usize,
    }

    impl Pieces {
        fn new(pieces: &[&'static [u8]]) -> Self {
            Self {
                left: pieces.iter().rev().copied().collect(),
                length: None,
                pulled: 0,
            }
        }
    }

    impl Chunks for Pieces {
        type Error = ();

        fn content_length(&self) -> Option<u64> {
            self.length
        }

        async fn chunk(&mut self) -> Result<Option<Bytes>, ()> {
            self.pulled += 1;
            Ok(self.left.pop().map(Bytes::from_static))
        }
    }

    async fn read(pieces: &[&'static [u8]], max: usize, over: Over) -> Result<(Vec<u8>, bool), ()> {
        let mut body = Pieces::new(pieces);
        tokio::time::timeout(Duration::from_secs(5), read_capped(&mut body, max, over))
            .await
            .expect("read within the time limit")
    }

    #[tokio::test]
    async fn a_body_under_or_at_the_cap_is_whole() {
        for over in [Over::Refuse, Over::Truncate] {
            assert_eq!(read(&[b"abc"], 5, over).await, Ok((b"abc".to_vec(), false)));
            assert_eq!(
                read(&[b"abcde"], 5, over).await,
                Ok((b"abcde".to_vec(), false))
            );
            assert_eq!(read(&[], 5, over).await, Ok((Vec::new(), false)));
        }
    }

    #[tokio::test]
    async fn pieces_are_joined_up_to_the_cap() {
        for over in [Over::Refuse, Over::Truncate] {
            let pieces: &[&[u8]] = &[b"ab", b"cd", b"e"];
            assert_eq!(read(pieces, 5, over).await, Ok((b"abcde".to_vec(), false)));
        }
    }

    #[tokio::test]
    async fn a_body_over_the_cap_is_cut_or_refused() {
        let pieces: &[&[u8]] = &[b"ab", b"cd", b"ef"];
        assert_eq!(
            read(pieces, 5, Over::Truncate).await,
            Ok((b"abcde".to_vec(), true))
        );
        assert_eq!(read(pieces, 5, Over::Refuse).await.map(|r| r.1), Ok(true));
        // One piece past the cap, and a piece after the cap was reached exactly.
        assert_eq!(
            read(&[b"abcdef"], 5, Over::Truncate).await,
            Ok((b"abcde".to_vec(), true))
        );
        assert_eq!(
            read(&[b"abcde", b"f"], 5, Over::Truncate).await,
            Ok((b"abcde".to_vec(), true))
        );
    }

    #[tokio::test]
    async fn a_length_announced_over_the_cap_is_refused_unread() {
        let mut body = Pieces::new(&[b"abc"]);
        body.length = Some(6);
        let (bytes, cut) = read_capped(&mut body, 5, Over::Refuse).await.unwrap();
        assert!(cut && bytes.is_empty());
        assert_eq!(body.pulled, 0);
        // Truncating ignores the announcement: it reads what fits.
        let mut body = Pieces::new(&[b"abc"]);
        body.length = Some(6);
        let (bytes, cut) = read_capped(&mut body, 5, Over::Truncate).await.unwrap();
        assert_eq!((bytes.as_slice(), cut), (&b"abc"[..], false));
    }
}
