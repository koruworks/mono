// SPDX-License-Identifier: MPL-2.0

use super::*;

#[test]
fn every_refusal_round_trips_through_its_typed_error() {
    let mut seen = std::collections::HashSet::new();
    for refused in Refused::ALL {
        assert!(seen.insert(refused.as_str()), "{refused:?} reuses a token");
        let error = refused.error();
        assert_eq!(error.code(), Code::SharedWorkspaceUnsupported);
        assert_eq!(Refused::of(&error), Some(*refused));
    }
    assert_eq!(Refused::of(&Error::bare(Code::ReadOnly)), None);
    assert_eq!(
        Refused::of(&Error::new(Code::SharedWorkspaceUnsupported, "unknown")),
        None
    );
}
