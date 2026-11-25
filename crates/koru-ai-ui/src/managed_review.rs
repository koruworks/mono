// SPDX-License-Identifier: MPL-2.0
//! Main-composer Routine review, using the existing reader and shared action card.
use super::*;
use koru_ai_core::Timestamp;
use koru_ai_core::bots::{BotChatPurpose, BotId};
use koru_ai_wire::bot_routines as wire;
use koru_draw::theme::tokens::{Profile, Space};
use koru_i18n::{Key as Words, t};
use uuid::Uuid;
mod card;
mod controls;

#[cfg(test)]
mod tests;

/// A composer attachment keeps its identity while a send is awaiting a receipt.
#[derive(Clone)]
pub(crate) struct Attachment {
    pub detail: wire::ReviewDetail,
    token: Uuid,
}

#[derive(Default)]
pub(crate) struct State {
    pub selected: Option<wire::ReviewDetail>,
    token: Uuid,
    items: Vec<wire::ReviewItem>,
    count: u64,
    next: Option<wire::Cursor>,
    stamp: Option<Timestamp>,
    pending: Option<(Uuid, wire::Command)>,
    requested_token: Uuid,
    failed: bool,
    open: bool,
    cursor: Part,
    scroll: f32,
    scroll_max: f32,
    header: Option<Rect>,
    body: Option<Rect>,
    footer: Option<Rect>,
    advance: bool,
    /// Where a pending Skip's result sat; the card resumes there once the
    /// refreshed queue arrives.
    skipped_at: Option<usize>,
    resume_at: Option<usize>,
    /// What the card last drew, kept while the next result loads.
    shown: Option<wire::ReviewDetail>,
    /// Each control where it was last drawn: hover, tooltips, presses.
    targets: Vec<(Part, Rect, bool)>,
    /// A whole result being read part by part to be copied.
    copying: Option<(Uuid, String)>,
    /// A save of the result as a document, kept after an uncertain answer.
    saving: Option<wire::Command>,
    save_waiting: bool,
    words: Option<card::WordsLayout>,
    /// Where the words were last drawn, scroll included.
    words_at: Option<Rect>,
    /// The words' selection, anchor then focus, in bytes.
    selection: Option<(usize, usize)>,
    selecting: bool,
    /// The link a press in the words landed on: followed on release unless
    /// the press became a selection, as a chat reply's link is.
    pressed_link: Option<String>,
    /// The result whose card's draft the person moved into the composer
    /// to edit: a button pressed then sends the composer's text as it.
    draft_editing: Option<Uuid>,
    /// **Clearing many at once** (Steven, 2026-11-24: "I have 308 events I
    /// won't be able to go through all of them"). Each Routine's share of
    /// the queue, from the last first page.
    routines: Vec<wire::RoutineShare>,
    /// Only this Routine's cards are shown.
    filter: Option<Uuid>,
    /// The count's menu is open.
    menu: bool,
    /// Where the menu was last drawn.
    menu_at: Option<Rect>,
    /// A clear waiting on the person's word: every Routine's, or one's.
    confirm: Option<Option<Uuid>>,
    /// The Routine to pause once its clear lands, at its revision.
    pause_after: Option<(Uuid, u32)>,
}

/// The most Routines the count's menu lists, most waiting first.
const MENU_ROUTINES: usize = 8;

/// The tallest the card grows before its result scrolls inside it.
const MAX_PANEL_H: f32 = 360.0;

/// One control of the review card, named rather than numbered: the header's
/// arrows and close, and the footer's actions.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub(crate) enum Part {
    Previous,
    Next,
    #[default]
    Close,
    More,
    Retry,
    Skip,
    /// **OK** (2026-11-23): seen, nothing to do.
    Ok,
    Copy,
    Save,
    /// **Run again** (Steven, 2026-11-24): the Routine runs once more, and
    /// this result is settled as seen once the new run has started — the
    /// new run brings its own card.
    RunAgain,
    /// One of the Bot's card's answers, by its place (2026-11-24).
    Action(u8),
    /// *Open* on one of the card's documents, by its place.
    Open(u8),
    /// Move the card's draft into the composer to edit it.
    EditDraft,
    /// Open the Routine's conversation, for a question the card cannot
    /// answer itself (2026-11-24).
    OpenConversation,
    /// The count, which opens the queue's menu (2026-11-24).
    Count,
    /// One of the menu's choices: `0` every Routine, then each listed one.
    Show(u8),
    /// The menu's *Clear all…*.
    ClearAll,
    /// The filter chip's close: every Routine's cards again.
    ShowEvery,
    /// The filter's *Clear these*.
    ClearThese,
    /// The confirmation's *Clear*.
    ConfirmClear,
    /// The confirmation's *Clear and pause the routine*.
    ConfirmPause,
    /// The confirmation's *Cancel*.
    CancelClear,
}

impl Part {
    fn name(self) -> &'static str {
        match self {
            Self::Previous => "review-previous",
            Self::Next => "review-next",
            Self::Close => "review-close",
            Self::More => "review-more",
            Self::Retry => "review-retry",
            Self::Skip => "review-skip",
            Self::Ok => "review-ok",
            Self::Copy => "review-copy",
            Self::Save => "review-save",
            Self::RunAgain => "review-run-again",
            Self::Action(i) => ["review-action-0", "review-action-1", "review-action-2"]
                .get(usize::from(i))
                .copied()
                .unwrap_or("review-action"),
            Self::Open(i) => [
                "review-open-0",
                "review-open-1",
                "review-open-2",
                "review-open-3",
            ]
            .get(usize::from(i))
            .copied()
            .unwrap_or("review-open"),
            Self::EditDraft => "review-edit-draft",
            Self::OpenConversation => "review-open-conversation",
            Self::Count => "review-count",
            Self::Show(i) => [
                "review-show-0",
                "review-show-1",
                "review-show-2",
                "review-show-3",
                "review-show-4",
                "review-show-5",
                "review-show-6",
                "review-show-7",
                "review-show-8",
            ]
            .get(usize::from(i))
            .copied()
            .unwrap_or("review-show"),
            Self::ClearAll => "review-clear-all",
            Self::ShowEvery => "review-show-every",
            Self::ClearThese => "review-clear-these",
            Self::ConfirmClear => "review-clear-confirm",
            Self::ConfirmPause => "review-clear-pause",
            Self::CancelClear => "review-clear-cancel",
        }
    }
    /// The footer's actions that lead it rather than keep its end.
    pub(crate) fn leads(self) -> bool {
        matches!(
            self,
            Self::Ok | Self::Action(_) | Self::ConfirmClear | Self::CancelClear
        )
    }
    /// A number of its own for each part, for tooltip identities.
    pub(crate) fn code(self) -> u64 {
        match self {
            Self::Previous => 0,
            Self::Next => 1,
            Self::Close => 2,
            Self::More => 3,
            Self::Retry => 4,
            Self::Skip => 5,
            Self::Ok => 6,
            Self::Copy => 7,
            Self::Save => 8,
            Self::RunAgain => 9,
            Self::EditDraft => 10,
            Self::OpenConversation => 11,
            Self::Count => 12,
            Self::ClearAll => 13,
            Self::ShowEvery => 14,
            Self::ClearThese => 15,
            Self::ConfirmClear => 16,
            Self::ConfirmPause => 17,
            Self::CancelClear => 18,
            Self::Action(i) => 0x100 | u64::from(i),
            Self::Open(i) => 0x200 | u64::from(i),
            Self::Show(i) => 0x300 | u64::from(i),
        }
    }
}

impl ChatSurface {
    pub(crate) fn attached_review(&self) -> Option<Attachment> {
        if !self.review.open {
            return None;
        }
        Some(Attachment {
            detail: self.review.selected.clone()?,
            token: self.review.token,
        })
    }
    pub(crate) fn take_review_context(&mut self) -> Option<Attachment> {
        let attachment = self.attached_review();
        self.review.open = false;
        self.review.selected = None;
        attachment
    }
    pub(crate) fn restore_review_context(&mut self, attachment: Option<Attachment>) {
        self.review.selected = attachment
            .filter(|a| {
                self.review_subject()
                    .is_some_and(|s| s.0.as_uuid() == a.detail.bot)
            })
            .map(|a| a.detail);
        self.review.shown = self.review.selected.clone();
        self.review.open = self.review.selected.is_some();
        self.review.token = Uuid::new_v4();
        self.review.scroll = 0.0;
    }
    pub(crate) fn review_send_ready(&self) -> bool {
        !self.review.open || self.review.selected.is_some()
    }
    pub(crate) fn review_context_changed(&self, old: Option<&Attachment>) -> bool {
        self.review.open && old.is_none_or(|a| a.token != self.review.token)
    }
    pub(crate) fn accepted_review_context(&mut self, attachment: &Attachment) {
        if self.review.token == attachment.token {
            self.take_review_context();
        }
        self.review.stamp = None;
        self.refresh_reviews();
    }
    pub(crate) fn suspend_reviews(&mut self) {
        self.review.stamp = None;
        self.review.failed = self.review.pending.is_some();
    }
    pub(crate) fn resume_reviews(&mut self) {
        if self.review.failed
            && let Some((_, command)) = self.review.pending.take()
        {
            self.request_review(command);
        } else {
            self.refresh_reviews();
        }
    }
    fn review_subject(&self) -> Option<(BotId, ChatId, Timestamp)> {
        let s = self.managed.as_ref()?;
        (s.snapshot.conversation.label.purpose == BotChatPurpose::Main).then_some((
            s.snapshot.conversation.label.bot_id,
            s.thread(),
            s.snapshot.conversation.chat.updated_at,
        ))
    }
    pub(crate) fn refresh_reviews(&mut self) {
        let Some((bot, _, stamp)) = self.review_subject() else {
            return;
        };
        if self.review.pending.is_none() && !self.review.failed && self.review.stamp != Some(stamp)
        {
            self.review.stamp = Some(stamp);
            self.request_review(wire::Command::Reviews {
                bot,
                before: None,
                routine: self.review.filter,
            });
        }
    }
    fn request_review(&mut self, command: wire::Command) -> bool {
        let Some((_, thread, _)) = self.review_subject() else {
            return false;
        };
        if self.review.pending.is_some() && !self.review.failed {
            return false;
        }
        let request = Uuid::new_v4();
        self.review.requested_token = self.review.token;
        self.review.failed = false;
        self.review.pending = Some((request, command.clone()));
        if !self.send_command(Command::RoutineReview {
            thread,
            request,
            command,
        }) {
            self.review.failed = true;
        }
        true
    }
    pub fn open_routine_result(&mut self, bot: BotId, occurrence: Uuid) -> bool {
        if self.review_subject().is_none_or(|s| s.0 != bot) {
            return false;
        }
        if self.review.pending.is_some() {
            return false;
        }
        self.review.open = true;
        self.review.token = Uuid::new_v4();
        self.review.scroll = 0.0;
        if let Some(item) = self
            .review
            .items
            .iter()
            .find(|item| item.occurrence == occurrence && item.question.is_some())
            .cloned()
        {
            let text = question_markdown(item.question.as_ref().expect("a question"));
            let detail = wire::ReviewDetail {
                replied: None,
                bot: bot.as_uuid(),
                item,
                text,
                offset: 0,
                next: None,
            };
            self.review.shown = Some(detail.clone());
            self.review.selected = Some(detail);
            self.review.selection = None;
            return true;
        }
        self.review.selected = None;
        self.request_review(wire::Command::Review {
            bot,
            occurrence,
            offset: 0,
        })
    }
    pub(crate) fn review_response(
        &mut self,
        thread: ChatId,
        request: Uuid,
        result: Result<wire::Response, koru_ai_wire::Failure>,
    ) -> bool {
        let Some((bot, current, _)) = self.review_subject() else {
            return false;
        };
        if thread != current || self.review.pending.as_ref().is_none_or(|p| p.0 != request) {
            return false;
        }
        let response = match result {
            Ok(value) => value,
            Err(failure) => {
                self.review.failed = true;
                self.status = Some(self.failure_words(&failure));
                return true;
            }
        };
        let (_, command) = self.review.pending.take().unwrap();
        match (command, response) {
            // A page read for another filter than the one shown now: read
            // again for this one.
            (wire::Command::Reviews { routine, .. }, wire::Response::Reviews { .. })
                if routine != self.review.filter =>
            {
                self.review.stamp = None;
                self.refresh_reviews();
            }
            // Nothing of the one Routine shown waits any more: show every
            // Routine's again.
            (wire::Command::Reviews { before: None, .. }, wire::Response::Reviews { page })
                if page.bot == bot.as_uuid() && self.review.filter.is_some() && page.count == 0 =>
            {
                self.review.routines = page.routines;
                self.review.filter = None;
                self.review.items.clear();
                self.review.next = None;
                self.review.resume_at = Some(0);
                self.review.stamp = None;
                self.refresh_reviews();
            }
            (wire::Command::Reviews { before, .. }, wire::Response::Reviews { page })
                if page.bot == bot.as_uuid() =>
            {
                if before.is_none() {
                    self.review.routines = page.routines.clone();
                }
                let previous_len = self.review.items.len();
                if self.review.count != page.count {
                    self.note_activity();
                }
                self.review.count = page.count;
                if before.is_none() {
                    self.review.items.clear();
                }
                for item in page.items {
                    if !self
                        .review
                        .items
                        .iter()
                        .any(|old| old.occurrence == item.occurrence)
                    {
                        self.review.items.push(item);
                    }
                }
                self.review.next = page.next;
                if self.review.open && (self.review.selected.is_none() || self.review.advance) {
                    let resume = self.review.resume_at.take();
                    let index = if self.review.advance {
                        previous_len
                    } else {
                        resume.map_or(0, |at| at.min(self.review.items.len().saturating_sub(1)))
                    };
                    self.review.advance = false;
                    if let Some(item) = self.review.items.get(index) {
                        self.open_routine_result(bot, item.occurrence);
                    } else if self.review.selected.is_none() {
                        // Nothing is waiting any more: the card has
                        // nothing to show.
                        self.review.open = false;
                    }
                }
            }
            (
                wire::Command::Review {
                    occurrence, offset, ..
                },
                wire::Response::Review { detail },
            ) if detail.bot == bot.as_uuid()
                && detail.item.occurrence == occurrence
                && detail.offset == offset
                && self
                    .review
                    .copying
                    .as_ref()
                    .is_some_and(|(o, words)| *o == occurrence && words.len() == offset) =>
            {
                self.copied_part(bot, occurrence, detail);
            }
            (
                wire::Command::Review {
                    occurrence, offset, ..
                },
                wire::Response::Review { detail },
            ) if detail.bot == bot.as_uuid()
                && detail.item.occurrence == occurrence
                && detail.offset == offset
                && self.review.requested_token == self.review.token =>
            {
                self.review.shown = Some(detail.clone());
                self.review.selected = Some(detail);
                self.review.selection = None;
                self.review.scroll = 0.0;
            }
            (
                wire::Command::ClearReviews { id, .. },
                wire::Response::ClearedReviews { request, .. },
            ) if id == request => {
                // What was cleared is gone: the card starts again from
                // whatever waits now, every Routine's.
                self.review.confirm = None;
                self.review.filter = None;
                self.review.items.clear();
                self.review.next = None;
                self.review.selected = None;
                self.review.shown = None;
                self.review.resume_at = Some(0);
                self.review.token = Uuid::new_v4();
                self.review.stamp = None;
                if let Some((routine, revision)) = self.review.pause_after.take() {
                    self.request_review(wire::Command::Enable {
                        id: Uuid::new_v4(),
                        bot,
                        routine,
                        revision,
                        enabled: false,
                    });
                } else {
                    self.refresh_reviews();
                }
                self.note_activity();
            }
            (wire::Command::Enable { .. }, wire::Response::Enabled { .. }) => {
                self.review.stamp = None;
                self.refresh_reviews();
            }
            (
                wire::Command::SaveReview { id, .. },
                wire::Response::SavedReview {
                    request,
                    document,
                    title,
                    ..
                },
            ) if id == request => {
                self.review.saving = None;
                self.apply_update(Update::Exported(
                    title,
                    Some(koru_ai_core::DocumentId::from_uuid(document)),
                ));
            }
            (
                wire::Command::RunNow { id, routine, .. },
                wire::Response::Started { request, .. },
            ) if id == request => {
                // The new run brings its own card: a result still waiting
                // is settled as seen, and the card moves on.
                if let Some(detail) = self.review_displayed().filter(|d| {
                    d.item.routine == routine && d.item.review.as_deref() == Some("pending")
                }) {
                    let occurrence = detail.item.occurrence;
                    self.review.skipped_at = Some(self.review_position().unwrap_or(0));
                    self.request_review(wire::Command::SkipReview {
                        id: Uuid::new_v4(),
                        bot,
                        occurrence,
                        done: true,
                    });
                }
            }
            (
                wire::Command::SkipReview { id, occurrence, .. },
                wire::Response::SkippedReview { request, item, .. },
            ) if id == request && item.occurrence == occurrence => {
                // A card closed while the skip was in flight stays closed.
                let resume = self.review.skipped_at.take().filter(|_| self.review.open);
                if self.review.requested_token == self.review.token {
                    self.take_review_context();
                    // Move on to whatever now waits in the skipped
                    // result's place; the refresh below opens it.
                    if let Some(at) = resume {
                        self.review.open = true;
                        self.review.token = Uuid::new_v4();
                        self.review.resume_at = Some(at);
                    }
                }
                self.review.stamp = None;
                self.refresh_reviews();
                self.note_activity();
            }
            _ => {
                self.review.stamp = None;
            }
        }
        if self.review.save_waiting
            && self.review.pending.is_none()
            && let Some(command) = self.review.saving.clone()
        {
            self.review.save_waiting = false;
            self.request_review(command);
        }
        self.messages_dirty = true;
        true
    }
    pub(crate) fn review_label(&self) -> Option<String> {
        self.review_subject()?;
        if self.review.failed {
            return Some(t(self.lang, Words::BotsRetry).into());
        }
        // Nothing waiting, nothing to count: a result reopened from a reply
        // is a reminder of what it said, not a queue (2026-11-23).
        let count = self.review_total();
        if count == 0 {
            return None;
        }
        Some(
            koru_i18n::time::LocaleFormat::for_system(Some(self.lang.tag()), None)
                .whole_number_input(count.min(u32::MAX as u64) as u32),
        )
    }
    /// Everything waiting, whichever Routine is shown.
    fn review_total(&self) -> u64 {
        if self.review.filter.is_some() {
            self.review
                .routines
                .iter()
                .map(|share| share.results + share.questions)
                .sum()
        } else {
            self.review.count
        }
    }
    fn number(&self, n: u64) -> String {
        koru_i18n::time::LocaleFormat::for_system(Some(self.lang.tag()), None)
            .whole_number_input(n.min(u32::MAX as u64) as u32)
    }
    /// The shares a clear of `routine` (or of every Routine) covers.
    fn clear_shares(&self, routine: Option<Uuid>) -> impl Iterator<Item = &wire::RoutineShare> {
        self.review
            .routines
            .iter()
            .filter(move |share| routine.is_none_or(|r| r == share.routine))
    }
    /// **The confirmation's words** (2026-11-24): what clearing means, and
    /// how many questions stay.
    fn clear_words(&self, routine: Option<Uuid>) -> String {
        let results: u64 = self.clear_shares(routine).map(|s| s.results).sum();
        let questions: u64 = self.clear_shares(routine).map(|s| s.questions).sum();
        let name = routine.and_then(|r| {
            self.review
                .routines
                .iter()
                .find(|s| s.routine == r)
                .map(|s| s.name.as_str())
        });
        let title = match (name, results) {
            (Some(name), 1) => {
                koru_i18n::fill(t(self.lang, Words::BotsReviewClearRoutineTitleOne), &[name])
            }
            (Some(name), n) => koru_i18n::fill(
                t(self.lang, Words::BotsReviewClearRoutineTitle),
                &[&self.number(n), name],
            ),
            (None, 1) => t(self.lang, Words::BotsReviewClearAllTitleOne).to_owned(),
            (None, n) => koru_i18n::fill(
                t(self.lang, Words::BotsReviewClearAllTitle),
                &[&self.number(n)],
            ),
        };
        let mut words = format!(
            "### {}\n\n{}",
            title.trim(),
            if name.is_some() {
                t(self.lang, Words::BotsReviewClearMeans)
            } else {
                t(self.lang, Words::BotsReviewClearMeansAll)
            }
        );
        match questions {
            0 => {}
            1 => {
                words.push_str("\n\n");
                words.push_str(t(self.lang, Words::BotsReviewClearQuestionStays));
            }
            n => {
                words.push_str("\n\n");
                words.push_str(&koru_i18n::fill(
                    t(self.lang, Words::BotsReviewClearQuestionsStay),
                    &[&self.number(n)],
                ));
            }
        }
        words
    }
    /// **Show only one Routine's cards**, or every Routine's again
    /// (2026-11-24). The card starts from that Routine's newest.
    fn show_only(&mut self, routine: Option<Uuid>) -> bool {
        self.review.menu = false;
        self.review.confirm = None;
        if self.review.filter == routine {
            return true;
        }
        self.review.filter = routine;
        self.review.items.clear();
        self.review.next = None;
        self.review.selected = None;
        self.review.open = true;
        self.review.token = Uuid::new_v4();
        self.review.resume_at = Some(0);
        self.review.stamp = None;
        self.refresh_reviews();
        true
    }
    /// **Clear what the confirmation names**, through the newest result
    /// it counted: one that arrives meanwhile stays. With `pause`, the
    /// Routine is paused once the clear lands.
    fn clear_reviews(&mut self, bot: BotId, pause: bool) -> bool {
        let Some(routine) = self.review.confirm else {
            return false;
        };
        let Some(through_ms) = self
            .clear_shares(routine)
            .filter(|s| s.results > 0)
            .map(|s| s.newest_ms)
            .max()
        else {
            self.review.confirm = None;
            return false;
        };
        self.review.pause_after = routine
            .filter(|_| pause)
            .and_then(|r| self.review.routines.iter().find(|s| s.routine == r))
            .filter(|s| s.enabled && s.revision > 0)
            .map(|s| (s.routine, s.revision));
        self.request_review(wire::Command::ClearReviews {
            id: Uuid::new_v4(),
            bot,
            routine,
            through_ms,
        })
    }
    /// The count's menu as it would be drawn now.
    fn review_menu(&self, id: Uuid) -> controls::Menu {
        let all: u64 = self
            .review
            .routines
            .iter()
            .map(|s| s.results + s.questions)
            .sum();
        let mut rows = vec![(
            Part::Show(0),
            t(self.lang, Words::BotsReviewShowAll).to_owned(),
            self.number(all),
            self.review.filter.is_none(),
        )];
        for (i, share) in self.review.routines.iter().take(MENU_ROUTINES).enumerate() {
            rows.push((
                Part::Show(i as u8 + 1),
                share.name.clone(),
                self.number(share.results + share.questions),
                self.review.filter == Some(share.routine),
            ));
        }
        let results: u64 = self.review.routines.iter().map(|s| s.results).sum();
        controls::Menu::new(&controls::MenuSpec {
            id,
            heading: t(self.lang, Words::BotsReviewShow),
            rows,
            clear: (results > 0).then(|| {
                (
                    Part::ClearAll,
                    koru_i18n::fill(
                        t(self.lang, Words::BotsReviewClearAll),
                        &[&self.number(results)],
                    ),
                )
            }),
            focused: (self.focus == Focus::RoutineReview).then_some(self.review.cursor),
        })
    }
    /// The menu's parts, in the keyboard's order.
    fn menu_parts(&self) -> Vec<Part> {
        let mut parts: Vec<Part> = (0..=self.review.routines.len().min(MENU_ROUTINES))
            .map(|i| Part::Show(i as u8))
            .collect();
        if self.review.routines.iter().any(|s| s.results > 0) {
            parts.push(Part::ClearAll);
        }
        parts
    }
    /// Where the selected result sits among the loaded waiting results.
    fn review_position(&self) -> Option<usize> {
        let selected = self.review_displayed()?;
        self.review
            .items
            .iter()
            .position(|item| item.occurrence == selected.item.occurrence)
    }
    fn review_selected_pending(&self) -> bool {
        self.review_displayed()
            .is_some_and(|d| matches!(d.item.review.as_deref(), Some("pending" | "question")))
    }
    /// The displayed item's waiting question, when it is one.
    fn review_question(&self) -> Option<&wire::WaitingQuestion> {
        self.review_displayed()?.item.question.as_ref()
    }
    /// **The question's answers as buttons**: one question with options,
    /// not secret, its Bot still listening. Anything else is answered in
    /// the Routine's conversation.
    fn question_options(&self) -> Option<Vec<String>> {
        let question = self.review_question()?;
        if !question.provider_available {
            return None;
        }
        let koru_ai_wire::bot_threads::Prompt::Questions { questions, .. } = &question.prompt
        else {
            return None;
        };
        let [only] = questions.as_slice() else {
            return None;
        };
        if only.secret || only.options.is_empty() {
            return None;
        }
        Some(only.options.iter().map(|o| o.label.clone()).collect())
    }
    /// **Answer, or decline, the waiting question** (2026-11-24): the same
    /// answer the question card in its conversation sends. The item leaves
    /// the queue at once; the next refresh agrees.
    fn answer_question(&mut self, choice: Option<usize>) -> bool {
        let Some(question) = self.review_question().cloned() else {
            return false;
        };
        let answers = match choice {
            None => None,
            Some(index) => {
                let koru_ai_wire::bot_threads::Prompt::Questions { questions, .. } =
                    &question.prompt
                else {
                    return false;
                };
                let Some((asked, option)) = questions
                    .first()
                    .and_then(|q| Some((q, q.options.get(index)?)))
                else {
                    return false;
                };
                Some(vec![koru_ai_wire::bot_threads::QuestionAnswer {
                    question_id: asked.id.clone(),
                    value: koru_ai_wire::bot_threads::QuestionAnswerValue::Option {
                        label: option.label.clone(),
                    },
                }])
            }
        };
        let sent = self.queue_command(Command::Engine {
            thread: question.thread,
            command: koru_ai_wire::bot_threads::Command::Answer {
                id: Uuid::new_v4(),
                question: question.id,
                answer: koru_ai_wire::bot_threads::Answer::Questions { answers },
            },
        });
        if !sent {
            return false;
        }
        let at = self.review_position().unwrap_or(0);
        self.review
            .items
            .retain(|item| item.occurrence != question.id);
        self.review.count = self.review.count.saturating_sub(1);
        self.review.selected = None;
        self.review.shown = None;
        let Some((bot, _, _)) = self.review_subject() else {
            return true;
        };
        match self
            .review
            .items
            .get(at.min(self.review.items.len().saturating_sub(1)))
        {
            Some(item) => {
                let occurrence = item.occurrence;
                self.open_routine_result(bot, occurrence);
            }
            None => self.review.open = false,
        }
        self.note_activity();
        true
    }
    fn review_can_step(&self, forward: bool) -> bool {
        match (forward, self.review_position()) {
            (false, Some(i)) => i > 0,
            (false, None) => false,
            (true, Some(i)) => i + 1 < self.review.items.len() || self.review.next.is_some(),
            // A result reopened from a reply is not in the queue: Next
            // starts the queue.
            (true, None) => !self.review.items.is_empty(),
        }
    }
    /// The footer's labelled actions: *Show more* reads on, *Retry* repeats
    /// a failed request, *Skip* dismisses a waiting result.
    fn review_actions(&self) -> Vec<(Part, String, bool)> {
        let mut actions = vec![];
        if let Some(routine) = self.review.confirm {
            let results: u64 = self.clear_shares(routine).map(|s| s.results).sum();
            actions.push((
                Part::ConfirmClear,
                koru_i18n::fill(
                    t(self.lang, Words::BotsReviewClearConfirm),
                    &[&self.number(results)],
                ),
                true,
            ));
            actions.push((
                Part::CancelClear,
                t(self.lang, Words::BotsReviewClearCancel).into(),
                false,
            ));
            if routine.is_some_and(|r| {
                self.review
                    .routines
                    .iter()
                    .any(|s| s.routine == r && s.enabled && s.revision > 0)
            }) {
                actions.push((
                    Part::ConfirmPause,
                    t(self.lang, Words::BotsReviewClearAndPause).into(),
                    false,
                ));
            }
            return actions;
        }
        if self.review_question().is_some() {
            match self.question_options() {
                Some(options) => actions.extend(
                    options
                        .into_iter()
                        .enumerate()
                        .map(|(i, label)| (Part::Action(i as u8), label, i == 0)),
                ),
                None => actions.push((
                    Part::OpenConversation,
                    t(self.lang, Words::BotsChildOpenConversation).into(),
                    true,
                )),
            }
            actions.push((
                Part::Skip,
                t(self.lang, Words::AiQuestionsSkip).into(),
                false,
            ));
            return actions;
        }
        if self.review_displayed().is_some_and(|d| d.next.is_some()) {
            actions.push((
                Part::More,
                t(self.lang, Words::RunActivityMore).into(),
                false,
            ));
        }
        if self.review.failed {
            actions.push((Part::Retry, t(self.lang, Words::BotsRetry).into(), true));
        }
        if self.review_selected_pending() {
            // OK leads the footer, before the result's icons (Steven: "Ok
            // [icons]"); Skip keeps the end. A card's own answers take OK's
            // place, in the Bot's order (2026-11-24).
            let answers: Vec<_> = self
                .review_card()
                .map(|card| {
                    card.actions
                        .iter()
                        .enumerate()
                        .map(|(i, a)| (Part::Action(i as u8), a.label.clone(), a.primary))
                        .collect()
                })
                .unwrap_or_default();
            if answers.is_empty() {
                actions.insert(
                    0,
                    (Part::Ok, t(self.lang, Words::BotsReviewOk).into(), false),
                );
            } else {
                for (at, answer) in answers.into_iter().enumerate() {
                    actions.insert(at, answer);
                }
            }
            actions.push((
                Part::Skip,
                t(self.lang, Words::AiQuestionsSkip).into(),
                false,
            ));
        }
        if self.review_displayed().is_some_and(|d| d.item.revision > 0) {
            // Before Skip, which keeps the end.
            let at = actions
                .iter()
                .position(|(part, _, _)| *part == Part::Skip)
                .unwrap_or(actions.len());
            actions.insert(
                at,
                (
                    Part::RunAgain,
                    t(self.lang, Words::BotsReviewRunAgain).into(),
                    false,
                ),
            );
        }
        actions
    }
    /// The parts the keyboard steps through, in order: the header's
    /// arrows that act now and Close, then the footer.
    fn review_parts(&self) -> Vec<Part> {
        if self.review.menu {
            return self.menu_parts();
        }
        let mut parts = vec![];
        if self.review_count_menu() {
            parts.push(Part::Count);
        }
        if self.review_can_step(false) {
            parts.push(Part::Previous);
        }
        if self.review_can_step(true) {
            parts.push(Part::Next);
        }
        parts.push(Part::Close);
        if self.review.filter.is_some() {
            parts.push(Part::ShowEvery);
            parts.push(Part::ClearThese);
        }
        parts.extend(self.review_actions().into_iter().map(|(part, _, _)| part));
        parts
    }
    /// The count opens the menu: there is a count, and something to list.
    fn review_count_menu(&self) -> bool {
        self.review_position_text().is_some()
            && !self.review.routines.is_empty()
            && self.review.confirm.is_none()
    }
    fn review_chrome(&mut self, id: Uuid, width: f32) -> controls::Chrome {
        let pending = self.review_selected_pending();
        let heading = if self.review_displayed().is_none() || pending {
            t(self.lang, Words::DelegateRunNeedsYou)
        } else {
            t(self.lang, Words::BotsReviewResult)
        };
        let position = self.review_position_text();
        let actions = self.review_actions();
        let shown = self.review_displayed().is_some() && self.review.confirm.is_none();
        let filter = self
            .review
            .filter
            .and_then(|r| self.review.routines.iter().find(|s| s.routine == r));
        let clear_these = filter.map(|share| {
            koru_i18n::fill(
                t(self.lang, Words::BotsReviewClearThese),
                &[&self.number(share.results)],
            )
        });
        let mut tools = vec![
            controls::Arrow {
                part: Part::Copy,
                enabled: shown,
                name: t(self.lang, Words::AiReplyCopy),
            },
            controls::Arrow {
                part: Part::Save,
                enabled: shown,
                name: t(self.lang, Words::AiReplySave),
            },
        ];
        let card = self.review_card().cloned();
        if card
            .as_ref()
            .and_then(|card| card.draft.as_ref())
            .is_some_and(|draft| draft.editable)
            && self.review_selected_pending()
        {
            tools.push(controls::Arrow {
                part: Part::EditDraft,
                enabled: shown,
                name: t(self.lang, Words::BotsReviewEditDraft),
            });
        }
        let documents: Vec<(Part, String, Option<String>)> = card
            .iter()
            .filter(|_| shown)
            .flat_map(|card| card.documents.iter().enumerate())
            .map(|(i, d)| (Part::Open(i as u8), d.label.clone(), d.detail.clone()))
            .collect();
        let spec = controls::Spec {
            id,
            heading,
            position: position.as_deref(),
            count_menu: self
                .review_count_menu()
                .then(|| t(self.lang, Words::BotsReviewCountMenu)),
            filter: filter
                .zip(clear_these.as_deref())
                .filter(|(share, _)| share.results > 0)
                .map(|(share, clear)| {
                    (
                        share.name.as_str(),
                        t(self.lang, Words::BotsReviewShowEvery),
                        clear,
                    )
                }),
            arrows: [
                controls::Arrow {
                    part: Part::Previous,
                    enabled: self.review_can_step(false),
                    name: t(self.lang, Words::BotsReviewPrevious),
                },
                controls::Arrow {
                    part: Part::Next,
                    enabled: self.review_can_step(true),
                    name: t(self.lang, Words::BotsReviewNext),
                },
                controls::Arrow {
                    part: Part::Close,
                    enabled: true,
                    name: t(self.lang, Words::ViewerClose),
                },
            ],
            tools: if shown && self.review_question().is_none() {
                &tools
            } else {
                &[]
            },
            documents: &documents,
            open: t(self.lang, Words::BotsReviewOpenDocument),
            actions: &actions,
            focused: (self.focus == Focus::RoutineReview).then_some(self.review.cursor),
            busy: self.review.pending.is_some() && !self.review.failed,
        };
        controls::Chrome::new(&mut self.engine, &spec, width)
    }
    /// "2 of 8" for a waiting result in the loaded queue; nothing for one
    /// reopened from a reply, which is not in the queue.
    fn review_position_text(&self) -> Option<String> {
        let index = self
            .review_position()
            .filter(|_| self.review_selected_pending())?;
        let format = koru_i18n::time::LocaleFormat::for_system(Some(self.lang.tag()), None);
        let number = |n: u64| format.whole_number_input(n.min(u32::MAX as u64) as u32);
        Some(koru_i18n::fill(
            t(self.lang, Words::BotsReviewPosition),
            &[
                &number(index as u64 + 1),
                &number(self.review.count.max(index as u64 + 1)),
            ],
        ))
    }
    /// The line above the result and the result's words.
    fn review_words(&self) -> (String, String) {
        if let Some(routine) = self.review.confirm {
            return (String::new(), self.clear_words(routine));
        }
        let Some(detail) = self.review_displayed() else {
            return (String::new(), t(self.lang, Words::SupportLoading).into());
        };
        let now = std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .map_or(0, |d| d.as_millis() as i64);
        let when = koru_i18n::time::relative_long(self.lang, detail.item.published_at_ms, now);
        let mut words = detail.text.clone();
        if detail.offset == 0
            && let Some(card) = &detail.item.shown_card
        {
            words = card_markdown(card, &words);
        }
        // **What the person replied** (2026-11-24): a result read again from
        // its run shows the answer it got.
        if let Some(replied) = detail.replied.as_deref().filter(|r| !r.trim().is_empty()) {
            words.push_str("\n\n---\n\n**");
            words.push_str(t(self.lang, Words::BotsReviewYouReplied));
            words.push_str("**\n\n");
            for line in replied.trim().lines() {
                words.push_str("> ");
                words.push_str(line);
                words.push('\n');
            }
        }
        (
            koru_i18n::fill(
                t(self.lang, Words::BotsReviewFrom),
                &[&detail.item.name, &when],
            ),
            words,
        )
    }
    /// The card the Bot showed with the displayed result.
    pub(crate) fn review_card(&self) -> Option<&koru_ai_core::bots::ResultCard> {
        self.review_displayed()?.item.shown_card.as_ref()
    }
    /// **Answer a card** (2026-11-24): the button's words, and the draft as
    /// the person left it, go to the Bot as their reply to this result —
    /// the same send as typing one with the card open — and the result is
    /// settled as seen.
    fn answer_card(&mut self, bot: BotId, index: usize) -> bool {
        let Some(detail) = self.review.selected.clone() else {
            return false;
        };
        let Some(card) = detail.item.shown_card.as_ref() else {
            return false;
        };
        let Some(action) = card.actions.get(index) else {
            return false;
        };
        if detail.item.review.as_deref() != Some("pending") {
            return false;
        }
        let editing = self.review.draft_editing == Some(detail.item.occurrence);
        let edited = editing.then(|| self.composer.message().markdown.trim().to_owned());
        let reply = card.reply(action, edited.as_deref().filter(|d| !d.is_empty()));
        let typing = (!editing).then(|| self.composer.stash());
        self.composer.set_message(&reply, |_| String::new());
        let sent = self.send_composer();
        if let Some(typing) = typing {
            self.composer.unstash(typing);
        }
        if !sent {
            return false;
        }
        self.review.draft_editing = None;
        self.review.skipped_at = Some(self.review_position().unwrap_or(0));
        self.request_review(wire::Command::SkipReview {
            id: Uuid::new_v4(),
            bot,
            occurrence: detail.item.occurrence,
            done: true,
        })
    }
    /// The composer's hint while a result card is attached.
    pub(crate) fn review_placeholder(&self) -> Option<String> {
        if !self.review.open {
            return None;
        }
        let state = self.managed.as_ref()?;
        self.review_subject()?;
        let ask = koru_i18n::fill(
            t(self.lang, Words::BotsReviewComposerPlaceholder),
            &[&state.snapshot.conversation.label.bot_name],
        );
        // The card's keys, from the registry, where hints are shown — only
        // for a waiting result: a reminder has nothing to skip.
        if !self.review_selected_pending() {
            return Some(ask);
        }
        let hint = |id| koru_keys::show_hint(id, koru_keys::Section::Guide);
        let keys = match (
            hint(koru_keys::ShortcutId::ReviewPrevious),
            hint(koru_keys::ShortcutId::ReviewNext),
            hint(koru_keys::ShortcutId::ReviewSkip),
        ) {
            (Some(previous), Some(next), Some(skip)) => koru_i18n::fill(
                t(self.lang, Words::BotsReviewComposerKeys),
                &[&previous, &next, &skip],
            ),
            _ => return Some(ask),
        };
        Some(format!("{ask} · {keys}"))
    }
    /// Whether `(x, y)` is on the open card: its header, body or footer.
    pub(crate) fn review_covers(&self, x: f32, y: f32) -> bool {
        self.review.open
            && [
                self.review.header,
                self.review.body,
                self.review.footer,
                self.review_menu_at(),
            ]
            .into_iter()
            .flatten()
            .any(|rect| rect.contains(x, y))
    }
    /// **Where the count's menu is drawn**, while it is open: it hangs
    /// over the card's words and the composer, and is the card there
    /// (Steven, 2026-11-24: "hovering over the entries shows the text
    /// cursor and clicking on them is not reliable").
    pub(crate) fn review_menu_at(&self) -> Option<Rect> {
        self.review
            .menu_at
            .filter(|_| self.review.open && self.review.menu)
    }

    /// The card's Save icon, when the name prompt was opened from it.
    pub(crate) fn review_save_anchor(&self, message: MessageId) -> Option<Rect> {
        if !self.review.open {
            return None;
        }
        let detail = self.review_displayed()?;
        if detail.item.reply != message.as_uuid() {
            return None;
        }
        self.review
            .targets
            .iter()
            .find(|(part, _, _)| *part == Part::Save)
            .map(|(_, rect, _)| *rect)
    }

    pub(crate) fn review_action(&mut self, part: Part) -> bool {
        let Some((bot, _, _)) = self.review_subject() else {
            return false;
        };
        if part == Part::Close {
            self.review.open = false;
            self.review.selected = None;
            self.review.resume_at = None;
            self.review.menu = false;
            self.review.confirm = None;
            self.focus = Focus::Composer;
            return true;
        }
        // **Clearing many at once** (2026-11-24).
        match part {
            Part::Count => {
                self.review.menu = !self.review.menu;
                if self.review.menu {
                    self.review.cursor = Part::Show(0);
                }
                return true;
            }
            Part::Show(0) | Part::ShowEvery => return self.show_only(None),
            Part::Show(i) => {
                let Some(routine) = self
                    .review
                    .routines
                    .get(usize::from(i) - 1)
                    .map(|s| s.routine)
                else {
                    return false;
                };
                return self.show_only(Some(routine));
            }
            Part::ClearAll | Part::ClearThese => {
                self.review.menu = false;
                self.review.confirm = Some(if part == Part::ClearAll {
                    None
                } else {
                    self.review.filter
                });
                self.review.scroll = 0.0;
                self.review.cursor = Part::ConfirmClear;
                return true;
            }
            Part::CancelClear => {
                self.review.confirm = None;
                self.review.cursor = Part::Close;
                return true;
            }
            Part::ConfirmClear | Part::ConfirmPause => {
                if self.review.pending.is_some() {
                    return false;
                }
                return self.clear_reviews(bot, part == Part::ConfirmPause);
            }
            _ => {}
        }
        if self.review_question().is_some()
            && matches!(part, Part::Action(_) | Part::Skip | Part::OpenConversation)
        {
            return match part {
                Part::Action(i) => self.answer_question(Some(usize::from(i))),
                // Skip declines: the Bot carries on without an answer.
                Part::Skip => self.answer_question(None),
                Part::OpenConversation => {
                    let Some(thread) = self.review_question().map(|q| q.thread) else {
                        return false;
                    };
                    let name = self
                        .managed
                        .as_ref()
                        .map(|state| state.snapshot.conversation.label.bot_name.clone())
                        .unwrap_or_default();
                    self.navigation_mut().open = Some((bot, name, thread));
                    true
                }
                _ => false,
            };
        }
        if part == Part::Copy {
            return self.copy_review(bot);
        }
        if let Part::Open(i) = part {
            let Some(document) = self
                .review_card()
                .and_then(|card| card.documents.get(usize::from(i)))
                .map(|d| d.document)
            else {
                return false;
            };
            self.request_document_open(koru_link::KoruLink::Document {
                document,
                node: None,
            });
            return true;
        }
        if part == Part::EditDraft {
            let Some((occurrence, draft)) = self.review_displayed().and_then(|d| {
                let draft = d.item.shown_card.as_ref()?.draft.as_ref()?;
                draft
                    .editable
                    .then(|| (d.item.occurrence, draft.text.clone()))
            }) else {
                return false;
            };
            self.composer.set_message(&draft, |_| String::new());
            self.review.draft_editing = Some(occurrence);
            self.focus = Focus::Composer;
            return true;
        }
        if part == Part::Save {
            return self.ask_review_save_name();
        }
        if part == Part::Retry {
            if self.review.failed
                && let Some((_, command)) = self.review.pending.take()
            {
                return self.request_review(command);
            }
            return false;
        }
        if self.review.pending.is_some() {
            return false;
        }
        match part {
            Part::Previous | Part::Next => {
                if !self.review_can_step(part == Part::Next) {
                    return false;
                }
                let next = match (part, self.review_position()) {
                    (Part::Previous, Some(i)) => i - 1,
                    (_, Some(i)) => i + 1,
                    _ => 0,
                };
                if let Some(item) = self.review.items.get(next) {
                    return self.open_routine_result(bot, item.occurrence);
                }
                if let Some(before) = self.review.next.clone() {
                    self.review.advance = true;
                    return self.request_review(wire::Command::Reviews {
                        bot,
                        before: Some(before),
                        routine: self.review.filter,
                    });
                }
                false
            }
            Part::Skip | Part::Ok => {
                let Some(detail) = self.review.selected.as_ref() else {
                    return false;
                };
                if detail.item.review.as_deref() != Some("pending") {
                    return false;
                }
                let occurrence = detail.item.occurrence;
                // After the skip lands, the card moves on to the result
                // that took this one's place.
                self.review.skipped_at = Some(self.review_position().unwrap_or(0));
                self.request_review(wire::Command::SkipReview {
                    id: Uuid::new_v4(),
                    bot,
                    occurrence,
                    done: part == Part::Ok,
                })
            }
            Part::More => {
                let Some((occurrence, offset)) = self
                    .review
                    .selected
                    .as_ref()
                    .and_then(|d| Some((d.item.occurrence, d.next?)))
                else {
                    return false;
                };
                self.request_review(wire::Command::Review {
                    bot,
                    occurrence,
                    offset,
                })
            }
            Part::Action(i) => self.answer_card(bot, usize::from(i)),
            Part::RunAgain => {
                let Some(item) = self.review_displayed().map(|d| d.item.clone()) else {
                    return false;
                };
                if item.revision == 0 {
                    return false;
                }
                self.request_review(wire::Command::RunNow {
                    id: Uuid::new_v4(),
                    bot,
                    routine: item.routine,
                    revision: item.revision,
                })
            }
            Part::Close
            | Part::Retry
            | Part::Copy
            | Part::Save
            | Part::Open(_)
            | Part::EditDraft
            | Part::OpenConversation
            | Part::Count
            | Part::Show(_)
            | Part::ClearAll
            | Part::ShowEvery
            | Part::ClearThese
            | Part::ConfirmClear
            | Part::ConfirmPause
            | Part::CancelClear => false,
        }
    }
    pub(crate) fn draw_review(&mut self, canvas: &mut Scene, root: Affine) {
        self.review.header = None;
        self.review.body = None;
        self.review.footer = None;
        self.review.targets.clear();
        self.review.words_at = None;
        if !self.review.open {
            // Closed: nothing is kept to show next time.
            self.review.shown = None;
            self.review.selection = None;
            self.review.selecting = false;
            return;
        }
        let Some((_, thread, _)) = self.review_subject() else {
            return;
        };
        let width = self.composer_hit_rect.w;
        let chrome = self.review_chrome(thread.as_uuid(), width);
        let header_h = chrome.header_height(width);
        let footer_h = chrome.footer_height(width);
        let (meta, words) = self.review_words();
        let (blocks, height) = self.review_words_layout(
            &words,
            (width - 2.0 * Space::S3.px(Profile::Desktop)).max(1.0),
        );
        let body = controls::body(&meta, blocks, height, self.review_selection_range());
        let content_h = controls::measure(&body, controls::BODY, width);
        let gap = Space::S2.px(Profile::Desktop);
        // The card fits its result, up to the room above the composer;
        // a long result scrolls inside it.
        let available =
            (self.composer_hit_rect.y - self.viewport.y - Space::S6.px(Profile::Desktop))
                .clamp(0.0, MAX_PANEL_H);
        let panel_h = (header_h + content_h + footer_h).min(available);
        let panel = Rect::new(
            self.composer_hit_rect.x,
            self.composer_hit_rect.y - panel_h - gap,
            width,
            panel_h,
        );
        let header = Rect::new(panel.x, panel.y, width, header_h.min(panel_h));
        let body_rect = Rect::new(
            panel.x,
            panel.y + header.h,
            width,
            (panel_h - header_h - footer_h).max(0.0),
        );
        let footer = (footer_h > 0.0)
            .then(|| Rect::new(panel.x, panel.y + panel_h - footer_h, width, footer_h));
        self.review.scroll_max = (content_h - body_rect.h).max(0.0);
        self.review.scroll = self.review.scroll.min(self.review.scroll_max);
        let _panel = scene::floating_panel_scope(
            canvas,
            root,
            panel.x,
            panel.y,
            panel.w,
            panel.h,
            &scene::Panel::popover(Space::S3.px(Profile::Desktop)),
        );
        chrome.draw(canvas, root, &mut self.engine, header, footer, self.pointer);
        let clip = vello::kurbo::Rect::new(
            body_rect.x as f64,
            body_rect.y as f64,
            (body_rect.x + body_rect.w) as f64,
            (body_rect.y + body_rect.h) as f64,
        );
        canvas.push_clip_layer(vello::peniko::Fill::NonZero, root, &clip);
        let area = Rect::new(
            body_rect.x,
            body_rect.y - self.review.scroll,
            width,
            content_h,
        );
        let frame = questions::elements::layout(&body, area, koru_draw::el::FrameCx::root());
        frame.paint(&body, canvas, root, &mut self.engine);
        self.review.words_at = frame.rect_of(controls::WORDS);
        canvas.pop_layer();
        self.review.targets = chrome.targets(header, footer);
        self.review.header = Some(header);
        self.review.body = Some(body_rect);
        self.review.footer = footer;
        self.review.menu_at = None;
        if self.review.menu {
            if !self.review_count_menu() {
                self.review.menu = false;
                return;
            }
            // Under the count, inside the card's width.
            let Some(count) = self
                .review
                .targets
                .iter()
                .find(|(part, _, _)| *part == Part::Count)
                .map(|(_, rect, _)| *rect)
            else {
                return;
            };
            let menu = self.review_menu(thread.as_uuid());
            let w = controls::MENU_W.min(width);
            let h = menu.height(w);
            let x = count.x.min(panel.x + width - w).max(panel.x);
            // Inside the window (Steven, 2026-11-24: "It can go out of the
            // viewport"): below the count when it fits, else above it,
            // else as low as the window lets it sit.
            let gap = Space::S1.px(Profile::Desktop);
            let top = self.viewport.y + gap;
            let bottom = self.viewport.y + self.viewport.h - gap;
            let below = count.y + count.h + gap;
            let above = count.y - gap - h;
            let y = if below + h <= bottom {
                below
            } else if above >= top {
                above
            } else {
                (bottom - h).max(top)
            };
            let at = Rect::new(x, y, w, h);
            menu.draw(canvas, root, &mut self.engine, at, self.pointer);
            // The menu lies over the card: its rows answer the pointer first.
            let mut targets = menu.targets(at);
            targets.append(&mut self.review.targets);
            self.review.targets = targets;
            self.review.menu_at = Some(at);
        }
    }
    pub(crate) fn review_press(&mut self, x: f32, y: f32) -> Option<bool> {
        let (_, thread, _) = self.review_subject()?;
        // The open menu lies over everything else here: its rows take the
        // press, and a press anywhere else only lets it go.
        if self.review.open && self.review.menu {
            self.focus = Focus::RoutineReview;
            if let Some(at) = self.review_menu_at()
                && at.contains(x, y)
            {
                if let Some(part) = self.review_menu(thread.as_uuid()).hit(at, x, y) {
                    self.review.cursor = part;
                    self.review_action(part);
                }
                return Some(true);
            }
            self.review.menu = false;
            return Some(true);
        }
        // A press in the result's words starts a selection; any other
        // press lets the old one go, as in a chat reply. A press on a link
        // follows it on release (2026-11-24: "Make URLs in the card
        // clickable").
        if self.review.open {
            self.review.pressed_link = self.review_link_at(x, y);
            if self.review_text_press(x, y) || self.review.pressed_link.is_some() {
                return Some(true);
            }
        }
        self.clear_review_selection();
        if self
            .composer_shell
            .as_ref()
            .and_then(|s| s.review())
            .is_some_and(|r| r.contains(x, y))
        {
            self.focus = Focus::RoutineReview;
            if self.review.failed
                && let Some((_, command)) = self.review.pending.take()
            {
                return Some(self.request_review(command));
            }
            self.review.open = !self.review.open;
            if self.review.open && self.review.selected.is_none() {
                self.review_action(Part::Next);
            }
            if !self.review.open {
                self.review.selected = None;
                self.review.resume_at = None;
            }
            return Some(true);
        }
        if !self.review.open {
            return None;
        }
        let header = self.review.header?;
        let footer = self.review.footer;
        if header.contains(x, y) || footer.is_some_and(|r| r.contains(x, y)) {
            let chrome = self.review_chrome(thread.as_uuid(), header.w);
            self.focus = Focus::RoutineReview;
            if let Some(part) = chrome.hit(header, footer, x, y) {
                self.review.cursor = part;
                self.review_action(part);
            }
            return Some(true);
        }
        if self.review.body.is_some_and(|r| r.contains(x, y)) {
            return Some(true);
        }
        None
    }
    pub(crate) fn review_key(
        &mut self,
        key: &Key,
        text: Option<&str>,
        mods: ModifiersState,
    ) -> Option<bool> {
        if self.review.open && self.review_subject().is_some() {
            let chord = |id| koru_keys::registry::get(id).chord.matches(key, text, mods);
            // Alt+S skips the result on the card wherever the keyboard is.
            if chord(koru_keys::ShortcutId::ReviewSkip) {
                return Some(self.review_action(Part::Skip));
            }
            // Escape lets go of a selection in the result first, then
            // closes the card, wherever the keyboard is.
            // The composer's own popup is closed by its Escape first.
            if matches!(key, Key::Named(NamedKey::Escape))
                && mods.is_empty()
                && !self.composer.picker_open()
            {
                if self.clear_review_selection() {
                    return Some(true);
                }
                if self.review.menu {
                    self.review.menu = false;
                    self.review.cursor = Part::Count;
                    return Some(true);
                }
                if self.review.confirm.is_some() {
                    return Some(self.review_action(Part::CancelClear));
                }
                return Some(self.review_action(Part::Close));
            }
            // ← and → step through the results while the card holds the
            // keyboard, or the composer is empty: a caret keeps its arrows.
            let arrows_free = self.focus == Focus::RoutineReview
                || (self.focus == Focus::Composer && self.composer.text().is_empty());
            if arrows_free && chord(koru_keys::ShortcutId::ReviewPrevious) {
                self.review_action(Part::Previous);
                return Some(true);
            }
            if arrows_free && chord(koru_keys::ShortcutId::ReviewNext) {
                self.review_action(Part::Next);
                return Some(true);
            }
        }
        if self.focus == Focus::Composer
            && mods.shift_key()
            && !koru_keys::is_chord(mods)
            && matches!(key, Key::Named(NamedKey::Tab))
            // The pill, or an open card with no pill (a reminder).
            && (self.review_label().is_some() || self.review.open)
        {
            self.focus = Focus::RoutineReview;
            self.review.cursor = self.review_parts()[0];
            return Some(true);
        }
        if self.focus != Focus::RoutineReview {
            return None;
        }
        let parts = self.review_parts();
        if !parts.contains(&self.review.cursor) {
            self.review.cursor = parts[0];
        }
        let at = parts
            .iter()
            .position(|part| *part == self.review.cursor)
            .unwrap_or(0);
        if self.review.menu
            && let Key::Named(named @ (NamedKey::ArrowDown | NamedKey::ArrowUp)) = key
        {
            let next = if *named == NamedKey::ArrowDown {
                (at + 1).min(parts.len() - 1)
            } else {
                at.saturating_sub(1)
            };
            self.review.cursor = parts[next];
            return Some(true);
        }
        match key {
            Key::Named(NamedKey::PageDown | NamedKey::PageUp) if self.review.open => {
                let page = self.review.body.map_or(0.0, |r| r.h);
                let direction = if matches!(key, Key::Named(NamedKey::PageDown)) {
                    1.0
                } else {
                    -1.0
                };
                self.review.scroll =
                    (self.review.scroll + direction * page).clamp(0.0, self.review.scroll_max);
                Some(true)
            }
            Key::Named(NamedKey::Escape) => Some(self.review_action(Part::Close)),
            Key::Named(NamedKey::Tab) => {
                if self.review.open && !mods.shift_key() && at + 1 < parts.len() {
                    self.review.cursor = parts[at + 1];
                } else if self.review.open && mods.shift_key() && at > 0 {
                    self.review.cursor = parts[at - 1];
                } else if mods.shift_key()
                    && (self.focus_managed_navigation(true)
                        || self.focus_managed_attention(true)
                        || self.step_managed_question(None, false)
                        || self.focus_last_work())
                {
                } else {
                    self.focus = Focus::Composer;
                }
                Some(true)
            }
            Key::Named(NamedKey::Enter | NamedKey::Space) if mods.is_empty() => {
                if self.review.open {
                    Some(self.review_action(self.review.cursor))
                } else {
                    self.review.open = true;
                    Some(self.review_action(Part::Next))
                }
            }
            _ => {
                self.focus = Focus::Composer;
                None
            }
        }
    }
    /// The pill's width: the compact action's content and air, and the
    /// extra its round ends need.
    pub(crate) fn review_control_width(&mut self, label: &str) -> f32 {
        ActionButton::new(label, ActionStyle::Primary, Some(icons::CARET_DOWN))
            .width(&mut self.engine)
            + 2.0 * Space::S1.px(Profile::Desktop)
    }
    /// **The review pill**: fully round, in the accent, its count and a
    /// chevron that turns up while the card is open and back as it closes.
    pub(crate) fn draw_review_control(&mut self, canvas: &mut Scene, root: Affine, rect: Rect) {
        let Some(label) = self.review_label() else {
            return;
        };
        self.review_chevron
            .set(self.review.open, std::time::Instant::now());
        let p = theme::p();
        let radius = rect.h * 0.5;
        let shape = scene::rrect(rect.x, rect.y, rect.w, rect.h, radius);
        let _scope = koru_draw::inspect::scope(
            "Routine review pill",
            "button",
            root,
            scene::rect(rect.x, rect.y, rect.w, rect.h),
            |record| record.property("radius", "h / 2", "fully round"),
        );
        scene::fill(canvas, root, p.accent, &shape);
        if rect.contains(self.pointer.0, self.pointer.1) {
            scene::fill(canvas, root, p.hover_tint, &shape);
        }
        if self.focus == Focus::RoutineReview {
            scene::stroke(
                canvas,
                root,
                p.accent,
                theme::BORDER_W,
                &scene::rrect(
                    rect.x - 2.0,
                    rect.y - 2.0,
                    rect.w + 4.0,
                    rect.h + 4.0,
                    radius + 2.0,
                ),
            );
        }
        let text = self.engine.simple_layout(&label, role::row());
        let caret = self
            .engine
            .icon_layout(icons::CARET_DOWN, ActionButton::ICON_SIZE)
            .width();
        let content = text.width() + ActionButton::GAP + caret;
        let x = rect.x + (rect.w - content) * 0.5;
        scene::draw_layout(
            canvas,
            root,
            &text,
            x,
            koru_ui::text_field::baseline_centred_y(&text, rect.y, rect.h),
            Some(p.on_accent),
        );
        paint_turning_caret(
            canvas,
            root,
            &mut self.engine,
            Rect::new(x + text.width() + ActionButton::GAP, rect.y, caret, rect.h),
            ActionButton::ICON_SIZE,
            self.review_chevron.progress(),
            p.on_accent,
        );
    }
    pub(crate) fn review_scroll(&mut self, delta: MouseScrollDelta) -> Option<bool> {
        if !self.review.open
            || !self
                .review
                .body
                .is_some_and(|r| r.contains(self.pointer.0, self.pointer.1))
        {
            return None;
        }
        let dy = match delta {
            MouseScrollDelta::LineDelta(_, y) => y * 24.0,
            MouseScrollDelta::PixelDelta(p) => p.y as f32,
        };
        self.review.scroll = (self.review.scroll - dy).clamp(0.0, self.review.scroll_max);
        Some(true)
    }
}

/// **A card's own words, then the Bot's** (2026-11-24): the title as a
/// heading, the body, and the draft quoted, drawn as the result's words
/// are; the Bot's words follow under a rule.
pub(crate) fn card_markdown(card: &koru_ai_core::bots::ResultCard, words: &str) -> String {
    let mut out = format!("### {}", card.title.trim());
    if let Some(body) = &card.body {
        out.push_str("\n\n");
        out.push_str(body.trim());
    }
    if let Some(draft) = &card.draft {
        out.push_str("\n\n");
        for line in draft.text.trim().lines() {
            out.push_str("> ");
            out.push_str(line);
            out.push('\n');
        }
    }
    if !words.trim().is_empty() {
        out.push_str("\n\n---\n\n");
        out.push_str(words);
    }
    out
}

/// **A waiting question's words** (2026-11-24): each question as a heading,
/// then its options with what the Bot said of each.
pub(crate) fn question_markdown(question: &wire::WaitingQuestion) -> String {
    use koru_ai_wire::bot_threads::Prompt;
    let mut out = String::new();
    match &question.prompt {
        Prompt::Questions { questions, .. } => {
            for asked in questions {
                if !out.is_empty() {
                    out.push_str("\n\n");
                }
                out.push_str("### ");
                out.push_str(asked.question.trim());
                for option in &asked.options {
                    out.push_str("\n\n- **");
                    out.push_str(option.label.trim());
                    out.push_str("**");
                    if !option.description.trim().is_empty() {
                        out.push_str(" — ");
                        out.push_str(option.description.trim());
                    }
                }
            }
        }
        Prompt::Approval { summary, .. } => {
            out.push_str("### ");
            out.push_str(summary.trim());
        }
    }
    out
}
