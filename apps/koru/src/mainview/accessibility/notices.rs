// SPDX-License-Identifier: MPL-2.0

//! **The window's notices, for a screen reader.**
//!
//! Two jobs, two kinds of node, for the reason `persistence.rs` gives:
//!
//! - **Answer on demand.** Each notice on screen is a silent
//!   [`Role::Label`] carrying what it says, its line and its actions' names,
//!   under one group, so a person walking the chrome can read what is up.
//! - **Say it once.** `s:notices#news` is a [`Role::Alert`] marked
//!   [`Live::Polite`], and a live region is spoken when its *name* changes. Its
//!   label is the stack's [`news`](koru_ui::NoticeStack::news): the last notice
//!   pushed that was not a progress stage, kept after its chip goes, so a
//!   newer notice fading never makes an older one news again, and a download's
//!   percentage turning over never speaks.
//!
//! Polite, never assertive: a notice reports something that already
//! happened, and nothing a person is typing should be interrupted for it.

use accesskit::{Live, Role};
use koru_i18n::{Key, t};
use koru_workspace_host::accessibility::{ControlPart, Revision, SemanticNode};

use super::{Shell, parts};
use crate::mainview::MainView;

/// The window's notice stack, as one object.
const NOTICES: &str = "notices";
/// One notice, by its stack handle. Never reused, so a request queued
/// against a notice that went cannot land on its successor.
const NOTICE: &str = "notice";
const NEWS: ControlPart = ControlPart::new("news");

impl MainView {
    pub(super) fn notice_semantics(&self, cx: &Shell) -> Option<SemanticNode> {
        let mut children: Vec<SemanticNode> = self
            .notices
            .visible()
            .iter()
            .rev()
            .enumerate()
            .map(|(index, entry)| {
                SemanticNode::new(
                    cx.instance(NOTICE, entry.id().get(), parts::ROOT),
                    Role::Label,
                )
                .with_label(sentence(&entry.toast))
                .with_position(index)
            })
            .collect();
        if let Some(news) = self.notices.news() {
            children.push(
                SemanticNode::new(cx.surface(NOTICES, NEWS), Role::Alert)
                    .with_label(news)
                    // On the leaf, never on the group: `live` is inherited,
                    // and the notices above must not speak on every pass.
                    .announcing(Live::Polite),
            );
        }
        (!children.is_empty()).then(|| {
            SemanticNode::new(cx.surface(NOTICES, parts::ROOT), Role::Group)
                .with_label(t(cx.lang, Key::A11yNotices))
                .with_children(children)
        })
    }

    pub(super) fn revise_notices(&self, rev: &mut Revision) {
        rev.u64(self.notices.visible().len() as u64);
        for entry in self.notices.visible() {
            rev.u64(entry.id().get());
            rev.str(entry.toast.message());
            rev.str(entry.toast.line_sentence().unwrap_or_default());
            rev.str(entry.toast.action().unwrap_or_default());
            rev.str(entry.toast.secondary().unwrap_or_default());
        }
        rev.str(self.notices.news().unwrap_or_default());
    }
}

/// What one chip says, as one sentence: the message, its line, then the
/// names of what can be pressed on it.
fn sentence(toast: &koru_ui::Toast) -> String {
    let mut out = toast.message().to_owned();
    for part in toast
        .line_sentence()
        .into_iter()
        .chain(toast.action())
        .chain(toast.secondary())
        .chain(toast.line_actions().iter().copied())
    {
        out.push_str(". ");
        out.push_str(part);
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::mainview::harness::container;
    use koru_workspace_host::accessibility::ViewSlot;

    fn notices_group(v: &MainView) -> Option<SemanticNode> {
        v.notice_semantics(&v.shell(ViewSlot::from_raw(1)))
    }

    /// Each notice up is readable, and the newest is the news, said politely.
    #[test]
    fn notices_are_readable_and_the_newest_is_spoken_once() {
        let (mut v, _w) = container();
        assert!(notices_group(&v).is_none(), "nothing to say, no group");
        assert!(koru_workspace_host::View::show_notice(
            &mut v,
            "Saved".into()
        ));
        assert!(koru_workspace_host::View::show_notice(
            &mut v,
            "Exported".into()
        ));
        let group = notices_group(&v).expect("a group");
        let labels: Vec<_> = group
            .children
            .iter()
            .map(|node| (node.label.clone(), node.live))
            .collect();
        assert_eq!(
            labels,
            [
                (Some("Exported".to_owned()), None),
                (Some("Saved".to_owned()), None),
                (Some("Exported".to_owned()), Some(Live::Polite)),
            ],
            "newest first, then the one live news node"
        );
    }
}
