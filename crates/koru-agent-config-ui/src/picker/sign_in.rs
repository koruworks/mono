// SPDX-License-Identifier: MPL-2.0

//! **An agent with no account, in the list's place** (Steven, 2026-12-02,
//! the board *koru-bots-model-picker*: "If the user has no account, show
//! the sign in method"). The agent's mark, *No Kimi account connected*,
//! what signing in brings, and *Sign in to Kimi*: the host signs in the
//! way the agent does — an account added in Koru for an agent that has
//! them, the agent's own sign-in command in a terminal otherwise. An API
//! key is not offered yet (decided 2026-12-02).
//!
//! ```text
//! col  Sign in                    centred in the list's room
//!   leaf Sign in mark             the agent's mark
//!   text Sign in title            No Kimi account connected
//!   text Sign in body             Sign in to Kimi. Models and effort …
//!   leaf Sign in button           Sign in to Kimi
//! ```

use koru_draw::brand::ProfileMark;
use koru_draw::el::{Action, Align, El, Key, Role, boxed, col, leaf, text};
use koru_draw::theme::{Ink, Metric, Space, roles};

use super::elements::{Pill, SURFACE, pill_width};

pub const SIGN_IN: &str = "Sign in";
pub const BUTTON: &str = "Sign in button";
/// *Sign in to Kimi*.
pub const SIGN_IN_KEY: Key = Key::surface(SURFACE, "sign-in");

const MARK: Metric = Metric::new("SIGN_IN_MARK", 28.0);

/// What the panel says.
#[derive(Clone, Debug, PartialEq)]
pub struct SignInSpec {
    pub mark: Option<ProfileMark>,
    /// *No Kimi account connected*.
    pub title: String,
    /// *Sign in to Kimi. Models and effort appear once an account is
    /// connected.*
    pub body: String,
    /// *Sign in to Kimi*.
    pub button: String,
}

impl SignInSpec {
    /// The panel as elements, filling the list's room.
    pub fn tree(&self) -> El {
        let mut block = col(SIGN_IN).fill().items_center().gap(Space::S2);
        block = block.child(boxed("Sign in top").fill());
        if let Some(mark) = self.mark {
            block = block.child(
                leaf(
                    "Sign in mark",
                    super::paint::ProviderMark {
                        mark,
                        ink: Ink::Secondary,
                        inset: 0.0,
                    },
                )
                .decorative()
                .w(MARK)
                .h(MARK),
            );
        }
        block
            .child(
                text(self.title.clone())
                    .role(roles::UI)
                    .ink(Ink::Primary)
                    .truncate(),
            )
            .child(
                text(self.body.clone())
                    .role(roles::META)
                    .ink(Ink::Secondary)
                    .wrap()
                    .pad_x(Space::S4)
                    .align_self(Align::Stretch),
            )
            .child(
                leaf(
                    BUTTON,
                    super::paint::SwitchLeaf {
                        label: self.button.clone(),
                        width: pill_width(&Pill {
                            label: self.button.clone(),
                            icon: None,
                            on: false,
                            disabled: false,
                        }),
                    },
                )
                .semantic()
                .id(SIGN_IN_KEY)
                .hit()
                .action(Action::Click)
                .semantics(Role::Button)
                .name_text(self.button.clone()),
            )
            .child(boxed("Sign in bottom").fill())
    }
}
