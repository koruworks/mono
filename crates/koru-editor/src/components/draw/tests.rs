// SPDX-License-Identifier: MPL-2.0

use super::*;

#[test]
fn a_long_command_label_and_reason_leave_a_gap() {
    let mut engine = koru_draw::text::TextEngine::new();
    for width in [120.0, 258.0, 324.0] {
        let (name, hint) = command_row_text(
            &mut engine,
            width,
            "Attachment with an especially long label",
            "Noch nicht in freigegebenen Arbeitsbereichen verfügbar",
            theme::role::ui(),
        );
        assert!(
            command_menu::LABEL_X
                + name.width()
                + hint.width()
                + COMMAND_RIGHT_PAD
                + if hint.width() > 0.0 {
                    COMMAND_TEXT_GAP
                } else {
                    0.0
                }
                <= width + 0.01
        );
    }
}
