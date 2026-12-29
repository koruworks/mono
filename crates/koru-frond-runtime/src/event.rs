// SPDX-License-Identifier: MPL-2.0

//! What a person did, as a Frond's `onEvent` hears it.

use serde::Serialize;

#[derive(Clone, Debug, PartialEq, Eq, Serialize)]
#[serde(
    tag = "type",
    rename_all = "snake_case",
    rename_all_fields = "camelCase"
)]
pub enum FrondEvent {
    Click {
        id: String,
    },
    Select {
        id: String,
        item_id: String,
    },
    ToggleExpand {
        id: String,
        item_id: String,
        expanded: bool,
    },
}
