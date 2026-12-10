// SPDX-License-Identifier: MPL-2.0

//! A whole picture from the Store's bounded scoped ranges: what the image
//! loader reads a shared document's pictures through. The ranges are faked
//! here; which pairs the Store answers for is the Store's own tests'.

use super::super::read_whole_scoped;
use koru_store_core::errors::{Code, Error};
use koru_store_core::model::BlobHash;
use koru_store_core::shared_blobs::MAX_RANGE;
const LIMIT: usize = MAX_RANGE * 4;

fn address(bytes: &[u8]) -> BlobHash {
    BlobHash::from_digest("b3", &koru_store_core::checksum(bytes)).unwrap()
}

/// What the Store's range read answers for `bytes`: at most `length`, short
/// only at the end. Every request is recorded.
fn ranges<'a>(
    bytes: &'a [u8],
    asked: &'a mut Vec<(u64, usize)>,
) -> impl FnMut(u64, usize) -> Result<Vec<u8>, Error> + 'a {
    move |offset, length| {
        asked.push((offset, length));
        let start = (offset as usize).min(bytes.len());
        let end = start.saturating_add(length).min(bytes.len());
        Ok(bytes[start..end].to_vec())
    }
}

#[test]
fn a_picture_larger_than_one_range_is_read_whole_and_checked() {
    let picture: Vec<u8> = (0..MAX_RANGE * 2 + 17).map(|i| (i % 251) as u8).collect();
    let mut asked = Vec::new();
    let read = read_whole_scoped(&address(&picture), LIMIT, ranges(&picture, &mut asked)).unwrap();
    assert_eq!(read, picture);
    assert_eq!(
        asked,
        [
            (0, MAX_RANGE),
            (MAX_RANGE as u64, MAX_RANGE),
            (2 * MAX_RANGE as u64, MAX_RANGE)
        ],
        "never more than one range at a time, and no range past the short one"
    );
}

/// An object exactly a whole number of ranges long ends on an empty range,
/// and so does an empty object.
#[test]
fn an_exact_multiple_of_the_range_and_an_empty_object_end_on_an_empty_range() {
    for picture in [vec![7u8; MAX_RANGE], Vec::new()] {
        let mut asked = Vec::new();
        let read =
            read_whole_scoped(&address(&picture), LIMIT, ranges(&picture, &mut asked)).unwrap();
        assert_eq!(read, picture);
        assert_eq!(asked.last(), Some(&(picture.len() as u64, MAX_RANGE)));
    }
}

/// Bytes that do not hash to the address the page names are never shown:
/// the scoped range makes no integrity claim of its own.
#[test]
fn bytes_that_do_not_match_their_address_are_refused() {
    let picture = b"the picture the page names".to_vec();
    let other = b"some other bytes entirely".to_vec();
    let mut asked = Vec::new();
    let error =
        read_whole_scoped(&address(&picture), LIMIT, ranges(&other, &mut asked)).unwrap_err();
    assert_eq!(error.code(), Code::CorruptState);
}

/// The Store's refusal is the answer, unchanged: a pair outside the sealed
/// list is `forbidden`, eligible bytes absent from this device are
/// `blob_not_found`. Nothing else is asked after it.
#[test]
fn a_refused_range_is_the_answer() {
    for code in [Code::Forbidden, Code::BlobNotFound] {
        let mut calls = 0;
        let error = read_whole_scoped(&address(b"x"), LIMIT, |_, _| {
            calls += 1;
            Err(Error::bare(code))
        })
        .unwrap_err();
        assert_eq!(error.code(), code);
        assert_eq!(calls, 1);
    }
}

/// A range longer than was asked for is not taken as the next part of the
/// picture.
#[test]
fn a_range_longer_than_asked_is_refused() {
    let error =
        read_whole_scoped(&address(b"x"), LIMIT, |_, length| Ok(vec![0; length + 1])).unwrap_err();
    assert_eq!(error.code(), Code::CorruptState);
}

#[test]
fn a_scoped_reply_stops_at_the_inline_limit() {
    let bytes = vec![23; 19];
    let mut asked = Vec::new();
    let error = read_whole_scoped(&address(&bytes), 18, ranges(&bytes, &mut asked)).unwrap_err();
    assert_eq!(error.code(), Code::PayloadTooLarge);
    assert_eq!(asked.len(), 1);
}

#[test]
fn transient_idempotency_conflict_is_retried_and_bounded() {
    let picture = b"shared picture bytes after join".to_vec();
    let mut calls = 0;
    let read = read_whole_scoped(&address(&picture), LIMIT, |offset, length| {
        calls += 1;
        if calls <= 2 {
            return Err(Error::bare(Code::IdempotencyConflict));
        }
        let start = (offset as usize).min(picture.len());
        let end = start.saturating_add(length).min(picture.len());
        Ok(picture[start..end].to_vec())
    })
    .unwrap();
    assert_eq!(read, picture);
    assert_eq!(calls, 3);

    let mut always_conflict_calls = 0;
    let error = read_whole_scoped(&address(&picture), LIMIT, |_, _| {
        always_conflict_calls += 1;
        Err(Error::bare(Code::IdempotencyConflict))
    })
    .unwrap_err();
    assert_eq!(error.code(), Code::IdempotencyConflict);
    assert_eq!(always_conflict_calls, 4);
}
