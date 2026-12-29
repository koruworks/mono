// SPDX-License-Identifier: MPL-2.0

//! What a Frond may ask for. **A closed list, and nothing by default**: a call
//! whose capability the manifest does not declare is refused at the call.

use serde::Deserialize;

use crate::error::{Code, FrondError};

#[derive(Copy, Clone, Debug, PartialEq, Eq, Hash, Deserialize)]
pub enum Capability {
    #[serde(rename = "workspace:read")]
    WorkspaceRead,
    #[serde(rename = "docs:read")]
    DocsRead,
    #[serde(rename = "host:document_editor")]
    HostDocumentEditor,
    #[serde(rename = "host:tasks_view")]
    HostTasksView,
}

impl Capability {
    pub const ALL: [Self; 4] = [
        Self::WorkspaceRead,
        Self::DocsRead,
        Self::HostDocumentEditor,
        Self::HostTasksView,
    ];

    pub const fn as_str(self) -> &'static str {
        match self {
            Self::WorkspaceRead => "workspace:read",
            Self::DocsRead => "docs:read",
            Self::HostDocumentEditor => "host:document_editor",
            Self::HostTasksView => "host:tasks_view",
        }
    }
}

/// The capabilities one Frond declared.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct Granted(Vec<Capability>);

impl Granted {
    pub fn new(declared: Vec<Capability>) -> Self {
        Self(declared)
    }

    pub fn has(&self, capability: Capability) -> bool {
        self.0.contains(&capability)
    }

    pub fn require(&self, capability: Capability) -> Result<(), FrondError> {
        if self.has(capability) {
            Ok(())
        } else {
            Err(FrondError::new(
                Code::CapabilityNotDeclared,
                capability.as_str(),
            ))
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn nothing_is_granted_that_was_not_declared() {
        let none = Granted::default();
        for capability in Capability::ALL {
            let refused = none.require(capability).unwrap_err();
            assert_eq!(refused.code, Code::CapabilityNotDeclared);
            assert_eq!(refused.detail, capability.as_str());
        }
        let one = Granted::new(vec![Capability::DocsRead]);
        assert!(one.require(Capability::DocsRead).is_ok());
        assert!(one.require(Capability::WorkspaceRead).is_err());
    }

    #[test]
    fn the_words_an_author_writes_are_the_words_we_read() {
        for capability in Capability::ALL {
            let written = format!("\"{}\"", capability.as_str());
            assert_eq!(
                serde_json::from_str::<Capability>(&written).unwrap(),
                capability
            );
        }
    }
}
