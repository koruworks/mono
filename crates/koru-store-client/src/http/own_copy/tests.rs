// SPDX-License-Identifier: MPL-2.0

use super::*;

struct AbortAtEnd(std::io::Cursor<&'static [u8]>);

impl Read for AbortAtEnd {
    fn read(&mut self, output: &mut [u8]) -> std::io::Result<usize> {
        let read = self.0.read(output)?;
        if read == 0 {
            Err(std::io::ErrorKind::ConnectionAborted.into())
        } else {
            Ok(read)
        }
    }
}

#[test]
fn own_copy_bundle_needs_the_guarded_eof_even_after_the_exact_byte_count() {
    let bytes = b"KORUremaining framed entries";
    let mut out = Vec::new();
    assert!(
        write_bundle(
            &mut AbortAtEnd(std::io::Cursor::new(bytes)),
            &mut out,
            bytes.len() as u64
        )
        .is_err()
    );
    assert_eq!(out, bytes);
    out.clear();
    write_bundle(&mut &bytes[..], &mut out, bytes.len() as u64).unwrap();
    assert_eq!(out, bytes);
    assert!(write_bundle(&mut &bytes[..], &mut Vec::new(), bytes.len() as u64 - 1).is_err());
    assert!(write_bundle(&mut &bytes[..], &mut Vec::new(), bytes.len() as u64 + 1).is_err());
}
