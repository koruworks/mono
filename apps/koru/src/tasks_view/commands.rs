// SPDX-License-Identifier: MPL-2.0

//! **What the store is told when a task is edited on the page.** The one place
//! a request becomes task commands, so the workspace window and a Frond's
//! cannot write a task two ways.

use koru_workspace_host::tasks::TaskCommand;

use super::Request;

/// The commands `request` is, in order. None for one that edits no task: it
/// opens something or asks for a menu, which is its window's to answer.
pub fn of(request: Request) -> Vec<TaskCommand> {
    let command = match request {
        Request::Many(requests) => return requests.into_iter().flat_map(of).collect(),
        Request::Complete {
            document,
            node,
            completed,
        } => TaskCommand::Complete {
            document,
            node,
            completed,
        },
        Request::Capture {
            title,
            due,
            list,
            priority,
            rank,
        } => TaskCommand::Create {
            title,
            due,
            list,
            priority,
            rank,
        },
        Request::SetList {
            document,
            node,
            list,
        } => TaskCommand::SetList {
            document,
            node,
            list,
        },
        Request::SetDue {
            document,
            node,
            due,
        } => TaskCommand::SetDue {
            document,
            node,
            due,
        },
        Request::SetPriority {
            document,
            node,
            priority,
        } => TaskCommand::SetPriority {
            document,
            node,
            priority,
        },
        Request::SetColor {
            document,
            node,
            color,
        } => TaskCommand::SetColor {
            document,
            node,
            color,
        },
        Request::SetRank {
            document,
            node,
            rank,
        } => TaskCommand::SetRank {
            document,
            node,
            rank,
        },
        Request::Retitle {
            document,
            node,
            title,
        } => TaskCommand::Retitle {
            document,
            node,
            title,
        },
        Request::Open { .. }
        | Request::ChoosePlace { .. }
        | Request::OpenNote { .. }
        | Request::RowMenu { .. }
        | Request::RowsMenu { .. }
        | Request::RemoveTasks { .. }
        | Request::ListColor { .. }
        | Request::RenameList { .. }
        | Request::PageMenu { .. }
        | Request::AttachmentMenu { .. }
        | Request::OpenAttachment { .. }
        | Request::LinkExisting { .. } => return Vec::new(),
    };
    vec![command]
}

#[cfg(test)]
mod tests {
    use koru_core::{DocumentId, NodeId};

    use super::*;

    #[test]
    fn a_batch_is_its_edits_in_order_and_opening_is_no_edit() {
        let (document, node) = (DocumentId::new(), NodeId::new());
        let done = Request::Complete {
            document,
            node,
            completed: true,
        };
        let named = Request::Retitle {
            document,
            node,
            title: "Call".into(),
        };
        let open = Request::Open {
            document,
            node,
            new_tab: false,
        };
        assert!(of(open.clone()).is_empty());
        let commands = of(Request::Many(vec![done, named, open]));
        assert!(matches!(
            &commands[..],
            [
                TaskCommand::Complete { completed: true, .. },
                TaskCommand::Retitle { title, .. },
            ] if title == "Call"
        ));
    }
}
