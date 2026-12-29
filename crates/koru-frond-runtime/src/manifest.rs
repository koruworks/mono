// SPDX-License-Identifier: MPL-2.0

//! `manifest.json`: what a Frond is called, where it starts and what it may
//! ask for. Read and judged before a line of its script is.

use serde::Deserialize;

use crate::capabilities::{Capability, Granted};
use crate::error::{Code, FrondError};

pub const FILE: &str = "manifest.json";
pub const MAX_BYTES: usize = 16 * 1024;
/// The only version there is. **Unstable**: it may change under a Frond
/// without notice until Fronds can be shared.
pub const VERSION: u64 = 1;

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Manifest {
    pub id: String,
    pub name: String,
    pub version: String,
    pub entry: String,
    pub granted: Granted,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct Written {
    #[allow(dead_code, reason = "read first, through `Versioned`")]
    manifest_version: u64,
    id: String,
    name: String,
    version: String,
    entry: String,
    capabilities: Vec<Capability>,
}

/// Read on its own, so a newer manifest is refused for its version and not
/// for a field this build has never heard of.
#[derive(Deserialize)]
struct Versioned {
    manifest_version: u64,
}

fn invalid(detail: impl Into<String>) -> FrondError {
    FrondError::new(Code::ManifestInvalid, detail)
}

impl Manifest {
    pub fn parse(raw: &[u8]) -> Result<Self, FrondError> {
        if raw.len() > MAX_BYTES {
            return Err(invalid(format!("{FILE} is larger than {MAX_BYTES} bytes")));
        }
        // Editors on Windows still write one.
        let raw = raw.strip_prefix(b"\xEF\xBB\xBF").unwrap_or(raw);
        let json = |error: serde_json::Error| invalid(format!("{FILE}: {error}"));
        let version = serde_json::from_slice::<Versioned>(raw)
            .map_err(json)?
            .manifest_version;
        if version != VERSION {
            return Err(FrondError::new(
                Code::ManifestVersionUnsupported,
                format!("manifest_version is {version}, and this Koru reads {VERSION}"),
            ));
        }
        let written: Written = serde_json::from_slice(raw).map_err(json)?;
        if !valid_id(&written.id) {
            return Err(invalid(
                "id: start with a small letter, then small letters, digits, dots and dashes, \
                 2 to 64 characters in all",
            ));
        }
        if written.name.trim().is_empty() || written.name.len() > 200 {
            return Err(invalid("name: 1 to 200 bytes"));
        }
        if written.version.trim().is_empty() || written.version.len() > 64 {
            return Err(invalid("version: 1 to 64 bytes"));
        }
        if !valid_entry(&written.entry) {
            return Err(invalid(
                "entry: a .js file inside the folder, written as a relative path with /",
            ));
        }
        Ok(Self {
            id: written.id,
            name: written.name,
            version: written.version,
            entry: written.entry,
            granted: Granted::new(written.capabilities),
        })
    }
}

fn valid_id(id: &str) -> bool {
    (2..=64).contains(&id.len())
        && id.starts_with(|c: char| c.is_ascii_lowercase())
        && id
            .chars()
            .all(|c| c.is_ascii_lowercase() || c.is_ascii_digit() || c == '.' || c == '-')
}

/// Decided from the spelling alone, before any file is looked for: no way up,
/// no root, no drive, no second separator.
fn valid_entry(entry: &str) -> bool {
    entry.ends_with(".js")
        && !entry.contains(['\\', ':', '\0'])
        && entry
            .split('/')
            .all(|part| !part.is_empty() && part != "." && part != "..")
}

#[cfg(test)]
mod tests {
    use super::*;

    fn with(field: &str, value: &str) -> String {
        let mut fields = vec![
            ("manifest_version", "1"),
            ("id", "\"koru.test\""),
            ("name", "\"Test\""),
            ("version", "\"0.1.0\""),
            ("entry", "\"frond.js\""),
            ("capabilities", "[\"docs:read\"]"),
        ];
        match fields.iter_mut().find(|(name, _)| *name == field) {
            Some(slot) => slot.1 = value,
            None => fields.push((field, value)),
        }
        let body: Vec<String> = fields
            .iter()
            .map(|(name, value)| format!("\"{name}\":{value}"))
            .collect();
        format!("{{{}}}", body.join(","))
    }

    fn refusal(field: &str, value: &str) -> Code {
        Manifest::parse(with(field, value).as_bytes())
            .unwrap_err()
            .code
    }

    #[test]
    fn a_plain_manifest_is_read() {
        let manifest = Manifest::parse(with("name", "\"Research Lab\"").as_bytes()).unwrap();
        assert_eq!(manifest.name, "Research Lab");
        assert!(manifest.granted.has(Capability::DocsRead));
        assert!(!manifest.granted.has(Capability::WorkspaceRead));
        let marked = [b"\xEF\xBB\xBF".as_slice(), with("id", "\"ab\"").as_bytes()].concat();
        assert!(Manifest::parse(&marked).is_ok());
    }

    #[test]
    fn a_newer_version_is_named_even_with_fields_we_do_not_know() {
        let newer = with("manifest_version", "2").replace("\"entry\"", "\"entries\"");
        assert_eq!(
            Manifest::parse(newer.as_bytes()).unwrap_err().code,
            Code::ManifestVersionUnsupported
        );
        assert_eq!(
            refusal("manifest_version", "0"),
            Code::ManifestVersionUnsupported
        );
    }

    #[test]
    fn an_entry_cannot_be_spelled_out_of_the_folder() {
        for entry in [
            "../frond.js",
            "a/../../frond.js",
            "/frond.js",
            "C:/frond.js",
            "a\\\\..\\\\frond.js",
            "./frond.js",
            "a//frond.js",
            "frond.mjs",
            "",
        ] {
            assert_eq!(
                refusal("entry", &format!("\"{entry}\"")),
                Code::ManifestInvalid,
                "{entry}"
            );
        }
        assert!(Manifest::parse(with("entry", "\"src/main.js\"").as_bytes()).is_ok());
    }

    #[test]
    fn unknown_fields_capabilities_and_bad_ids_are_refused() {
        assert_eq!(refusal("network", "true"), Code::ManifestInvalid);
        assert_eq!(
            refusal("capabilities", "[\"net:fetch\"]"),
            Code::ManifestInvalid
        );
        for id in ["\"A\"", "\"a\"", "\"1ab\"", "\"a b\"", "\"\""] {
            assert_eq!(refusal("id", id), Code::ManifestInvalid, "{id}");
        }
        let long = format!("\"{}\"", "n".repeat(MAX_BYTES));
        assert_eq!(refusal("name", &long), Code::ManifestInvalid);
    }
}
