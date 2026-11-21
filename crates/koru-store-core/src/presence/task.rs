// SPDX-License-Identifier: MPL-2.0
//! Ephemeral task caret geometry. Draft text is never transmitted.
use super::{Input, InvalidPresence, View, nonzero};
use uuid::Uuid;
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct TaskCaret {
    /// None is Add a task; otherwise the existing task's identity.
    pub task: Option<(Uuid, Uuid)>,
    /// Offset from the text field start, in millionths of a task row's height.
    pub x: i32,
}
impl TaskCaret {
    pub fn fits(&self, view: View) -> bool {
        matches!(view, View::TaskList { .. } | View::TaskBucket { .. })
            && self
                .task
                .is_none_or(|(document, node)| !document.is_nil() && !node.is_nil())
    }
    pub(super) fn write(&self, out: &mut Vec<u8>) -> Result<(), InvalidPresence> {
        out.push(u8::from(self.task.is_some()));
        if let Some((document, node)) = self.task {
            nonzero(document)?;
            nonzero(node)?;
            out.extend_from_slice(document.as_bytes());
            out.extend_from_slice(node.as_bytes());
        }
        out.extend_from_slice(&self.x.to_be_bytes());
        Ok(())
    }
    pub(super) fn read(input: &mut Input<'_>) -> Result<Self, InvalidPresence> {
        let task = match input.byte()? {
            0 => None,
            1 => Some((input.id()?, input.id()?)),
            _ => return Err(InvalidPresence),
        };
        Ok(Self {
            task,
            x: input.i32()?,
        })
    }
}
