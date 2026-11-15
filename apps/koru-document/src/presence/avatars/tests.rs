// SPDX-License-Identifier: MPL-2.0

use super::*;

#[test]
fn a_disabled_or_too_narrow_header_has_no_slot() {
    let band = Rect::new(10.0, 0.0, 400.0, 32.0);
    assert_eq!(header_slot(band, false, 0.0), None);
    assert_eq!(header_slot(band, true, 400.0), None);
}
