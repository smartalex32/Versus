use super::*;
use std::io;

#[test]
fn equality_is_independent_of_read_boundaries() {
    let left = Path::new("left");
    let right = Path::new("right");
    for (other, expected) in [
        (&b"abcdefghij"[..], true),
        (&b"abcdefghiX"[..], false),
        (&b"abcdefghi"[..], false),
        (&b"abcdefghijk"[..], false),
    ] {
        // The first four-byte chunk arrives as one byte, two bytes and one byte.
        let uneven = (&b"a"[..]).chain(&b"bc"[..]).chain(&b"defghij"[..]);
        assert_eq!(
            buffered_readers_equal((left, uneven), (right, other), 4, None).unwrap(),
            Some(expected)
        );
    }
}

#[test]
fn interrupted_read_does_not_discard_a_partial_chunk() {
    struct InterruptedOnce(bool);

    impl Read for InterruptedOnce {
        fn read(&mut self, _: &mut [u8]) -> io::Result<usize> {
            if std::mem::replace(&mut self.0, false) {
                return Err(io::ErrorKind::Interrupted.into());
            }
            Ok(0)
        }
    }

    let interrupted = (&b"a"[..]).chain(InterruptedOnce(true)).chain(&b"bcd"[..]);
    assert_eq!(
        buffered_readers_equal(
            (Path::new("left"), interrupted),
            (Path::new("right"), &b"abcd"[..]),
            4,
            None,
        )
        .unwrap(),
        Some(true)
    );
}

#[test]
fn cancellation_between_chunks_stops_before_the_next_read() {
    struct CancelAfterChunk<'a>(&'a AtomicBool);

    impl Read for CancelAfterChunk<'_> {
        fn read(&mut self, buffer: &mut [u8]) -> io::Result<usize> {
            assert!(
                !self.0.swap(true, Ordering::Relaxed),
                "unexpected next read"
            );
            buffer.copy_from_slice(b"abcd");
            Ok(buffer.len())
        }
    }

    let cancelled = AtomicBool::new(false);
    assert_eq!(
        buffered_readers_equal(
            (Path::new("left"), &b"abcdefgh"[..]),
            (Path::new("right"), CancelAfterChunk(&cancelled)),
            4,
            Some(&cancelled),
        )
        .unwrap(),
        None
    );
}

#[test]
fn error_after_a_short_read_reports_the_failing_path() {
    struct FailedRead;

    impl Read for FailedRead {
        fn read(&mut self, _: &mut [u8]) -> io::Result<usize> {
            Err(io::Error::other("lost connection"))
        }
    }

    let right = Path::new("right");
    let error = buffered_readers_equal(
        (Path::new("left"), &b"abcd"[..]),
        (right, (&b"a"[..]).chain(FailedRead)),
        4,
        None,
    )
    .unwrap_err();
    assert_eq!(error.path.as_deref(), Some(right));
    assert_eq!(error.kind, CompareErrorKind::Io);
}
