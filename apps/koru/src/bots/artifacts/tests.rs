// SPDX-License-Identifier: MPL-2.0
use super::*;
use koru_ai_core::bots::{BotArtifactCursor, BotArtifactKind};

fn artifact(title: &str) -> BotArtifact {
    BotArtifact {
        id: uuid::Uuid::new_v4(),
        kind: BotArtifactKind::Page,
        document: None,
        workspace: None,
        title: title.into(),
        saved_at_ms: 1,
        routine: Some("Weekly market digest".into()),
    }
}

#[test]
fn reads_once_then_again_only_when_owed_and_keeps_rows_on_failure() {
    let bot = BotId::mint();
    let mut list = Artifacts::default();
    list.set_bot(bot);
    let Some(Command::Artifacts { seq, .. }) = list.read() else {
        panic!("the first read")
    };
    assert!(list.read().is_none(), "one read at a time");
    assert!(list.answer(
        seq,
        bot,
        Ok(BotArtifactPage {
            artifacts: vec![artifact("Market digest")],
            next_cursor: Some(BotArtifactCursor {
                saved_at_ms: 1,
                id: uuid::Uuid::nil(),
            }),
        })
    ));
    assert_eq!(list.items().len(), 1);
    assert!(list.more() && !list.loading());
    assert!(list.read().is_none(), "nothing owed");
    list.owe_read();
    let Some(Command::Artifacts { seq, .. }) = list.read() else {
        panic!("the owed read")
    };
    assert!(list.answer(seq, bot, Err(Failure::Unanswered)));
    assert!(list.failed());
    assert_eq!(list.items().len(), 1, "a failed read keeps the rows");
    list.set_bot(BotId::mint());
    assert!(list.items().is_empty() && list.loading());
}
