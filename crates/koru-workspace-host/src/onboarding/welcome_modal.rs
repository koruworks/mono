// SPDX-License-Identifier: MPL-2.0

//! **The first-run plan picker modal** (`O1`, `Screen::Entry` in
//! `workspace_modal` mode): floating card over the live workspace shell with
//! Free (1 GB) and Paid (Sprout / Grove / Forest, loaded dynamically from
//! `koru.do/v1/app/pricing`) side by side, a Monthly / Yearly billing toggle,
//! Forest TB stepper + Contact us over 10 TB, *Already have an account? Sign
//! in*, and *Continue offline without an account*.
//!
//! Geometry comes from one element tree laid out per frame; drawing,
//! hit-testing, and accessibility all read `frame.node(key).rect`.

use super::*;

pub(super) mod leaves;
pub(super) mod tokens;

use koru_draw::el::{
    Align, El, Frame, FrameCx, Interaction, Key as ElKey, Length, Look, Ring, Spacing, StateRecipe,
    col, leaf, row, spacer, text,
};
use koru_draw::theme::{Ink, Line, Radius, Space, Surface, roles};
use koru_i18n::{Key as T, t};

use leaves::{
    BillingPillLeaf, CheckFeatureLeaf, LinkLeaf, LogoLeaf, MutedLinkLeaf, PlanActionButtonLeaf,
    PriceDisplayLeaf, StaticStorageLeaf, StepperButtonLeaf, StorageSegmentLeaf,
};
use tokens::*;

const SURFACE: &str = "welcome-modal";

pub(super) const KEY_CARD: ElKey = ElKey::surface(SURFACE, "card");
pub(super) const KEY_TITLE: ElKey = ElKey::surface(SURFACE, "title");
pub(super) const KEY_LEAD: ElKey = ElKey::surface(SURFACE, "lead");
pub(super) const KEY_BILLING_TRACK: ElKey = ElKey::surface(SURFACE, "billing-track");
pub(super) const KEY_BILLING_MONTHLY: ElKey = ElKey::surface(SURFACE, "billing-monthly");
pub(super) const KEY_BILLING_YEARLY: ElKey = ElKey::surface(SURFACE, "billing-yearly");
pub(super) const KEY_FREE_CARD: ElKey = ElKey::surface(SURFACE, "free-card");
pub(super) const KEY_FREE_CTA: ElKey = ElKey::surface(SURFACE, "free-cta");
pub(super) const KEY_PAID_CARD: ElKey = ElKey::surface(SURFACE, "paid-card");
pub(super) const KEY_PAID_TRACK: ElKey = ElKey::surface(SURFACE, "paid-storage-track");
pub(super) const KEY_TIER_0: ElKey = ElKey::surface(SURFACE, "tier-0");
pub(super) const KEY_TIER_1: ElKey = ElKey::surface(SURFACE, "tier-1");
pub(super) const KEY_TIER_2: ElKey = ElKey::surface(SURFACE, "tier-2");
pub(super) const KEY_TB_DEC: ElKey = ElKey::surface(SURFACE, "tb-dec");
pub(super) const KEY_TB_INC: ElKey = ElKey::surface(SURFACE, "tb-inc");
pub(super) const KEY_PAID_CTA: ElKey = ElKey::surface(SURFACE, "paid-cta");
pub(super) const KEY_SIGN_IN_LINK: ElKey = ElKey::surface(SURFACE, "sign-in-link");
pub(super) const KEY_OFFLINE_LINK: ElKey = ElKey::surface(SURFACE, "offline-link");
pub(super) const KEY_STATUS: ElKey = ElKey::surface(SURFACE, "status");
pub(super) const KEY_RECOVERY: ElKey = ElKey::surface(SURFACE, "recovery");

const WINDOW: &str = "Welcome modal window";
const CARD: &str = "Welcome modal card";

static ROW_STATES: StateRecipe = StateRecipe {
    name: "welcome choice row",
    base: Look::NONE,
    selected: Look::NONE,
    hover: Look::bg(Surface::Hover),
    pressed: Look::bg(Surface::Hover),
    selected_hover: Look::bg(Surface::Hover),
    selected_pressed: Look::bg(Surface::Hover),
    disabled: Look::NONE,
    focus: Some(Ring::Line(Line::Focus)),
};

fn tier_key(index: usize) -> Option<ElKey> {
    match index {
        0 => Some(KEY_TIER_0),
        1 => Some(KEY_TIER_1),
        2 => Some(KEY_TIER_2),
        _ => None,
    }
}

fn hit_for_key(key: ElKey) -> Option<Hit> {
    Some(match key {
        k if k == KEY_BILLING_MONTHLY => Hit::BillingMonthly,
        k if k == KEY_BILLING_YEARLY => Hit::BillingYearly,
        k if k == KEY_FREE_CTA => Hit::ChooseFree,
        k if k == KEY_TIER_0 => Hit::PlanTier(0),
        k if k == KEY_TIER_1 => Hit::PlanTier(1),
        k if k == KEY_TIER_2 => Hit::PlanTier(2),
        k if k == KEY_TB_DEC => Hit::MaxTbDecrement,
        k if k == KEY_TB_INC => Hit::MaxTbIncrement,
        k if k == KEY_PAID_CTA => Hit::ChoosePaid,
        k if k == KEY_SIGN_IN_LINK => Hit::WelcomeExisting,
        k if k == KEY_OFFLINE_LINK => Hit::ContinueOffline,
        k if k == KEY_RECOVERY => Hit::Recovery,
        _ => return None,
    })
}

pub(super) fn key_for_hit(hit: Hit) -> Option<ElKey> {
    Some(match hit {
        Hit::BillingMonthly => KEY_BILLING_MONTHLY,
        Hit::BillingYearly => KEY_BILLING_YEARLY,
        Hit::ChooseFree => KEY_FREE_CTA,
        Hit::PlanTier(i) => tier_key(i)?,
        Hit::MaxTbDecrement => KEY_TB_DEC,
        Hit::MaxTbIncrement => KEY_TB_INC,
        Hit::ChoosePaid => KEY_PAID_CTA,
        Hit::WelcomeExisting => KEY_SIGN_IN_LINK,
        Hit::ContinueOffline => KEY_OFFLINE_LINK,
        Hit::Recovery => KEY_RECOVERY,
        _ => return None,
    })
}

impl OnboardingView {
    pub(super) fn welcome_modal_shows_primary(&self) -> bool {
        false
    }

    pub(super) fn welcome_modal_initial_focus(&self) -> usize {
        self.welcome_modal_controls()
            .iter()
            .position(|hit| *hit == Hit::ChooseFree)
            .unwrap_or(0)
    }

    pub(super) fn welcome_modal_controls(&self) -> Vec<Hit> {
        if self.setup_finishing {
            return Vec::new();
        }
        let mut controls = vec![Hit::BillingMonthly, Hit::BillingYearly, Hit::ChooseFree];
        let tier_count = self.pricing.paid.tiers.len().min(3);
        for i in 0..tier_count {
            controls.push(Hit::PlanTier(i));
        }
        if self
            .pricing
            .paid
            .tiers
            .get(self.welcome_tier_index)
            .is_some_and(|t| t.graduated.is_some())
        {
            controls.push(Hit::MaxTbDecrement);
            controls.push(Hit::MaxTbIncrement);
        }
        controls.push(Hit::ChoosePaid);
        controls.push(Hit::WelcomeExisting);
        controls.push(Hit::ContinueOffline);
        if self.recovery_offered() {
            controls.push(Hit::Recovery);
        }
        controls
    }

    pub(super) fn activate_welcome_modal(&mut self, hit: Hit) {
        if self.setup_finishing {
            return;
        }
        match hit {
            Hit::BillingMonthly => {
                self.welcome_billing = WelcomeBillingInterval::Monthly;
                self.error = None;
            }
            Hit::BillingYearly => {
                self.welcome_billing = WelcomeBillingInterval::Yearly;
                self.error = None;
            }
            Hit::PlanTier(index) => {
                if index < self.pricing.paid.tiers.len() {
                    self.welcome_tier_index = index;
                    self.error = None;
                }
            }
            Hit::MaxTbDecrement => {
                if let Some(grad) = self
                    .pricing
                    .paid
                    .tiers
                    .get(self.welcome_tier_index)
                    .and_then(|t| t.graduated)
                {
                    self.welcome_max_tb = self.welcome_max_tb.saturating_sub(1).max(grad.min_tb);
                }
            }
            Hit::MaxTbIncrement => {
                if let Some(grad) = self
                    .pricing
                    .paid
                    .tiers
                    .get(self.welcome_tier_index)
                    .and_then(|t| t.graduated)
                {
                    let custom_sentinel = grad.max_tb + 1;
                    self.welcome_max_tb = (self.welcome_max_tb + 1).min(custom_sentinel);
                }
            }
            Hit::ChooseFree => {
                self.welcome_chosen_plan = Some(WelcomePlanChoice::Free);
                self.welcome_path = WelcomePath::CreateAccount;
                self.modal_account_flow = true;
                if self.reopen_account_creation() {
                    return;
                }
                self.telemetry.push(Telemetry::EntryEmail);
                self.begin_browser_signin(BrowserProvider::Email);
            }
            Hit::ChoosePaid => {
                let selection = self.pricing.paid_selection(
                    self.welcome_tier_index,
                    self.welcome_billing,
                    self.welcome_max_tb,
                );
                if selection.is_custom {
                    let url = self
                        .pricing
                        .contact_url(koru_env::value(koru_env::name::KORU_SUPPORT_URL).as_deref());
                    self.pending = Some(Action::OpenExternalUrl(url));
                    return;
                }
                self.welcome_chosen_plan = Some(WelcomePlanChoice::Paid {
                    tier_index: self.welcome_tier_index,
                    interval: self.welcome_billing,
                    max_tb: self.welcome_max_tb,
                });
                self.welcome_path = WelcomePath::CreateAccount;
                self.modal_account_flow = true;
                if self.reopen_account_creation() {
                    return;
                }
                self.telemetry.push(Telemetry::EntryEmail);
                self.begin_browser_signin(BrowserProvider::Email);
            }
            Hit::WelcomeExisting => {
                self.welcome_chosen_plan = Some(WelcomePlanChoice::ExistingSignIn);
                self.welcome_path = WelcomePath::ExistingAccount;
                self.modal_account_flow = true;
                if self.reopen_account_creation() {
                    return;
                }
                self.telemetry.push(Telemetry::EntryEmail);
                self.begin_browser_signin(BrowserProvider::Email);
            }
            Hit::ContinueOffline => {
                self.welcome_chosen_plan = None;
                self.welcome_path = WelcomePath::Offline;
                self.telemetry.push(Telemetry::EntryOffline);
                self.show_setup();
            }
            Hit::Recovery if self.recovery_offered() => self.open_recovery(),
            _ => {}
        }
    }

    fn welcome_modal_tree(&mut self) -> El {
        let lang = self.language;
        let controls = self.controls();
        let focused = self
            .keyboard_focus
            .then(|| controls.get(self.focus).copied())
            .flatten();
        let hover = self.hover;
        let area = self.setup_area();
        let margin = Spacing::from(WELCOME_CARD_MARGIN).px(koru_draw::theme::Profile::Desktop);
        let card_w = WELCOME_PLANS_MAX_W
            .value
            .min((area.w - margin * 2.0).max(600.0));
        let width = Length::Runtime(card_w, "welcome plans modal width");

        let is_yearly = self.welcome_billing == WelcomeBillingInterval::Yearly;
        let catalog = self.pricing.clone();
        let paid_view = catalog.paid_selection(
            self.welcome_tier_index,
            self.welcome_billing,
            self.welcome_max_tb,
        );
        let active_graduated = catalog
            .paid
            .tiers
            .get(self.welcome_tier_index)
            .and_then(|t| t.graduated);

        let monthly_pill = BillingPillLeaf::new(
            &mut self.engine,
            &catalog.billing.monthly,
            None,
            !is_yearly,
            hover == Some(Hit::BillingMonthly),
            focused == Some(Hit::BillingMonthly),
        );
        let yearly_pill = BillingPillLeaf::new(
            &mut self.engine,
            &catalog.billing.yearly,
            Some(&catalog.billing.save_badge),
            is_yearly,
            hover == Some(Hit::BillingYearly),
            focused == Some(Hit::BillingYearly),
        );
        let billing_track = row("Billing toggle track")
            .id(KEY_BILLING_TRACK)
            .items_center()
            .pad(Space::S0_5)
            .gap(Space::S1)
            .child(
                leaf("Monthly billing", monthly_pill)
                    .semantic()
                    .id(KEY_BILLING_MONTHLY)
                    .hit(),
            )
            .child(
                leaf("Yearly billing", yearly_pill)
                    .semantic()
                    .id(KEY_BILLING_YEARLY)
                    .hit(),
            );

        let title_col = col("Welcome title block")
            .fill()
            .gap(Space::S1)
            .child(
                row("Welcome brand row")
                    .items_center()
                    .gap(WELCOME_LOGO_GAP)
                    .child(leaf("Koru logo", LogoLeaf).decorative())
                    .child(
                        text(t(lang, T::WelcomeModalTitle))
                            .named("Welcome title")
                            .role(roles::SUBTITLE)
                            .emphasis(true)
                            .id(KEY_TITLE),
                    ),
            )
            .child(
                text(t(lang, T::WelcomePlanSubtitle))
                    .named("Welcome lead")
                    .role(roles::UI)
                    .ink(Ink::Secondary)
                    .wrap()
                    .id(KEY_LEAD),
            );

        let header = row("Welcome header")
            .items_center()
            .gap(WELCOME_PLANS_GAP)
            .child(title_col)
            .child(billing_track);

        // --- Left card: Free (1 GB) ---
        let mut free_col_1 = col("Free features col 1").fill().gap(Space::S1_5);
        let mut free_col_2 = col("Free features col 2").fill().gap(Space::S1_5);
        let mid = catalog.free.features.len().div_ceil(2);
        for (i, feat) in catalog.free.features.iter().enumerate() {
            let item = leaf(
                "Free feature",
                CheckFeatureLeaf {
                    label: feat.clone(),
                },
            )
            .decorative();
            if i < mid {
                free_col_1 = free_col_1.child(item);
            } else {
                free_col_2 = free_col_2.child(item);
            }
        }
        let free_features = row("Free features")
            .gap(Space::S2)
            .child(free_col_1)
            .child(free_col_2);

        let free_card = col("Free plan card")
            .id(KEY_FREE_CARD)
            .fill()
            .pad(PLAN_CARD_PAD)
            .gap(Space::S3)
            .child(
                col("Free heading")
                    .gap(Space::S1)
                    .child(
                        text(catalog.free.name.clone())
                            .role(roles::SUBTITLE)
                            .emphasis(true),
                    )
                    .child(
                        text(catalog.free.description.clone())
                            .role(roles::META)
                            .ink(Ink::Secondary)
                            .wrap(),
                    ),
            )
            .child(
                col("Free storage")
                    .gap(Space::S1_5)
                    .child(
                        text(catalog.free.storage_caption.clone())
                            .role(roles::META)
                            .ink(Ink::Secondary),
                    )
                    .child(
                        leaf(
                            "Free storage amount",
                            StaticStorageLeaf {
                                label: catalog.free.storage_amount.clone(),
                            },
                        )
                        .decorative(),
                    ),
            )
            .child(
                col("Free price")
                    .gap(Space::S0_5)
                    .child(
                        leaf(
                            "Free price amount",
                            PriceDisplayLeaf {
                                amount: catalog.free.price.clone(),
                                period: String::new(),
                                compact: false,
                            },
                        )
                        .decorative(),
                    )
                    .child(
                        text(catalog.free.billing_note.clone())
                            .role(roles::META)
                            .ink(Ink::Secondary),
                    ),
            )
            .child(
                leaf(
                    "Get started for free",
                    PlanActionButtonLeaf {
                        label: catalog.free.cta.clone(),
                        primary: false,
                        hovered: hover == Some(Hit::ChooseFree),
                        focused: focused == Some(Hit::ChooseFree),
                    },
                )
                .semantic()
                .id(KEY_FREE_CTA)
                .hit(),
            )
            .child(free_features)
            .child(spacer());

        // --- Right card: Paid (Sprout / Grove / Forest) ---
        let mut storage_row = row("Paid storage options")
            .id(KEY_PAID_TRACK)
            .pad(Space::S1)
            .gap(Space::S1);
        for (i, tier) in catalog.paid.tiers.iter().take(3).enumerate() {
            if let Some(key) = tier_key(i) {
                storage_row = storage_row.child(
                    leaf(
                        "Storage option",
                        StorageSegmentLeaf {
                            label: tier.storage_label.clone(),
                            selected: self.welcome_tier_index == i,
                            hovered: hover == Some(Hit::PlanTier(i)),
                            focused: focused == Some(Hit::PlanTier(i)),
                        },
                    )
                    .semantic()
                    .fill()
                    .id(key)
                    .hit(),
                );
            }
        }

        let mut paid_storage_col = col("Paid storage")
            .gap(Space::S1_5)
            .child(
                text(catalog.paid.storage_caption.clone())
                    .role(roles::META)
                    .ink(Ink::Secondary),
            )
            .child(storage_row);

        if let Some(grad) = active_graduated {
            let can_dec = self.welcome_max_tb > grad.min_tb;
            let can_inc = self.welcome_max_tb <= grad.max_tb;
            let stepper = row("Forest TB stepper")
                .items_center()
                .gap(Space::S1_5)
                .child(
                    leaf(
                        "Decrease storage",
                        StepperButtonLeaf {
                            symbol: "−",
                            disabled: !can_dec,
                            hovered: hover == Some(Hit::MaxTbDecrement),
                            focused: focused == Some(Hit::MaxTbDecrement),
                        },
                    )
                    .semantic()
                    .id(KEY_TB_DEC)
                    .hit(),
                )
                .child(
                    text(paid_view.storage_label.clone())
                        .role(roles::META)
                        .emphasis(true),
                )
                .child(
                    leaf(
                        "Increase storage",
                        StepperButtonLeaf {
                            symbol: "+",
                            disabled: !can_inc,
                            hovered: hover == Some(Hit::MaxTbIncrement),
                            focused: focused == Some(Hit::MaxTbIncrement),
                        },
                    )
                    .semantic()
                    .id(KEY_TB_INC)
                    .hit(),
                );
            let extra_row = row("Forest extra storage")
                .items_center()
                .gap(Space::S2)
                .child(
                    col("Forest extra copy")
                        .fill()
                        .gap(Space::S0)
                        .child(
                            text(catalog.paid.extra_storage_title.clone())
                                .role(roles::META)
                                .emphasis(true),
                        )
                        .child(
                            text(paid_view.extra_rate_text.clone().unwrap_or_default())
                                .role(roles::META)
                                .ink(Ink::Secondary)
                                .wrap(),
                        ),
                )
                .child(stepper);
            paid_storage_col = paid_storage_col.child(extra_row);
        }

        let paid_features = col("Paid features")
            .gap(Space::S1_5)
            .child(
                leaf(
                    "Everything in Free",
                    CheckFeatureLeaf {
                        label: catalog.paid.feature_everything_free.clone(),
                    },
                )
                .decorative(),
            )
            .child(
                leaf(
                    "Paid storage feature",
                    CheckFeatureLeaf {
                        label: paid_view.feature_storage.clone(),
                    },
                )
                .decorative(),
            )
            .child(
                leaf(
                    "No periodic check-ins",
                    CheckFeatureLeaf {
                        label: catalog.paid.feature_no_checkins.clone(),
                    },
                )
                .decorative(),
            );

        let paid_card = col("Paid plan card")
            .id(KEY_PAID_CARD)
            .fill()
            .pad(PLAN_CARD_PAD)
            .gap(Space::S3)
            .child(
                col("Paid heading")
                    .gap(Space::S1)
                    .child(
                        text(paid_view.tier_name.clone())
                            .role(roles::SUBTITLE)
                            .emphasis(true)
                            .ink(Ink::Accent),
                    )
                    .child(
                        text(paid_view.description.clone())
                            .role(roles::META)
                            .ink(Ink::Secondary)
                            .wrap(),
                    ),
            )
            .child(paid_storage_col)
            .child(
                col("Paid price")
                    .gap(Space::S0_5)
                    .child(
                        leaf(
                            "Paid price amount",
                            PriceDisplayLeaf {
                                amount: paid_view.price.clone(),
                                period: paid_view.period.clone(),
                                compact: paid_view.is_custom,
                            },
                        )
                        .decorative(),
                    )
                    .child(
                        text(paid_view.billing_note.clone())
                            .role(roles::META)
                            .ink(Ink::Secondary)
                            .wrap(),
                    ),
            )
            .child(
                leaf(
                    "Paid CTA",
                    PlanActionButtonLeaf {
                        label: paid_view.cta_label.clone(),
                        primary: true,
                        hovered: hover == Some(Hit::ChoosePaid),
                        focused: focused == Some(Hit::ChoosePaid),
                    },
                )
                .semantic()
                .id(KEY_PAID_CTA)
                .hit(),
            )
            .child(paid_features)
            .child(spacer());

        let plans_row = row("Plans row")
            .gap(WELCOME_PLANS_GAP)
            .child(free_card)
            .child(paid_card);

        let sign_in_link = LinkLeaf::new(
            &mut self.engine,
            t(lang, T::WelcomeModalSignInLink),
            false,
            false,
            hover == Some(Hit::WelcomeExisting),
            focused == Some(Hit::WelcomeExisting),
        );
        let offline_link = MutedLinkLeaf::new(
            &mut self.engine,
            t(lang, T::WelcomeContinueOffline),
            hover == Some(Hit::ContinueOffline),
            focused == Some(Hit::ContinueOffline),
        );

        let footer_row = row("Welcome footer row")
            .items_center()
            .gap(Space::S2)
            .child(
                row("Sign in prompt")
                    .items_center()
                    .gap(Space::S1)
                    .child(
                        text(t(lang, T::WelcomeModalAlreadyHaveAccount))
                            .role(roles::META)
                            .ink(Ink::Secondary),
                    )
                    .child(
                        leaf("Sign in", sign_in_link)
                            .semantic()
                            .id(KEY_SIGN_IN_LINK)
                            .hit(),
                    ),
            )
            .child(spacer())
            .child(
                leaf("Continue offline without an account", offline_link)
                    .semantic()
                    .id(KEY_OFFLINE_LINK)
                    .hit(),
            );

        let mut card = col(CARD)
            .id(KEY_CARD)
            .w(width)
            .max_w(WELCOME_PLANS_MAX_W)
            .pad(WELCOME_SHEET_PAD)
            .gap(WELCOME_PLANS_GAP)
            .child(header)
            .child(plans_row);

        if let Some(error) = self.error.clone() {
            card = card.child(
                text(error)
                    .named("Welcome status")
                    .role(roles::META)
                    .ink(Ink::Notice)
                    .wrap()
                    .id(KEY_STATUS),
            );
        }

        card = card.child(footer_row);

        if self.recovery_offered() {
            card = card.child(
                text(t(lang, T::OnboardingRecoveryLink))
                    .named("Recovery link")
                    .role(roles::META)
                    .ink(Ink::Accent)
                    .wrap()
                    .align_self(Align::Centre)
                    .radius(Radius::M)
                    .states(&ROW_STATES)
                    .id(KEY_RECOVERY)
                    .hit()
                    .focusable(),
            );
        }

        col(WINDOW)
            .items_center()
            .pad_x(WELCOME_CARD_MARGIN)
            .child(spacer())
            .child(card)
            .child(spacer())
    }

    pub(super) fn welcome_modal_frame(&mut self) -> (El, Frame) {
        let tree = self.welcome_modal_tree();
        let controls = self.controls();
        let interaction = Interaction {
            hot: self.hover.and_then(key_for_hit),
            pressed: None,
            focused: self
                .keyboard_focus
                .then(|| controls.get(self.focus).copied().and_then(key_for_hit))
                .flatten(),
        };
        let area = self.setup_area();
        let frame = tree.layout(
            &mut self.engine,
            &mut self.setup_cache,
            area,
            FrameCx::root().with_interaction(interaction),
        );
        (tree, frame)
    }

    pub(super) fn welcome_modal_hit(&mut self, x: f32, y: f32) -> Option<Hit> {
        if self.setup_finishing {
            return None;
        }
        let (_, frame) = self.welcome_modal_frame();
        let key = frame.hit_at(x, y)?;
        hit_for_key(key)
    }

    pub(super) fn welcome_modal_field_press(&mut self, _x: f32, _y: f32) -> Option<usize> {
        None
    }

    pub(super) fn welcome_modal_drag(&mut self, _x: f32) -> bool {
        false
    }

    pub(super) fn draw_welcome_modal(&mut self, canvas: &mut Scene, root: Affine) {
        let (tree, frame) = self.welcome_modal_frame();
        let Some(card) = frame.node(KEY_CARD).map(|node| node.rect) else {
            return;
        };
        let _panel = scene::floating_panel_scope(
            canvas,
            root,
            card.x,
            card.y,
            card.w,
            card.h,
            &scene::Panel::popover(WELCOME_CARD_RADIUS.value),
        );
        let p = theme::p();
        if let Some(track) = frame.node(KEY_BILLING_TRACK).map(|node| node.rect) {
            scene::fill(
                canvas,
                root,
                p.code_bg,
                &scene::rrect(track.x, track.y, track.w, track.h, track.h * 0.5),
            );
        }
        if let Some(track) = frame.node(KEY_PAID_TRACK).map(|node| node.rect) {
            scene::fill(
                canvas,
                root,
                p.code_bg,
                &scene::rrect(track.x, track.y, track.w, track.h, 10.0),
            );
        }
        frame.paint(&tree, canvas, root, &mut self.engine);
        if let Some(rect) = frame.node(KEY_FREE_CARD).map(|node| node.rect) {
            scene::stroke(
                canvas,
                root,
                p.panel_border,
                1.0,
                &scene::rrect(rect.x, rect.y, rect.w, rect.h, PLAN_CARD_RADIUS.value),
            );
        }
        if let Some(rect) = frame.node(KEY_PAID_CARD).map(|node| node.rect) {
            scene::stroke(
                canvas,
                root,
                p.accent,
                1.5,
                &scene::rrect(rect.x, rect.y, rect.w, rect.h, PLAN_CARD_RADIUS.value),
            );
        }
    }
}
