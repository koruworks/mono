// SPDX-License-Identifier: MPL-2.0

//! Display Codex file citations without changing the answer stored in chat.
//! The path is only opened after a person clicks its projected link.
//!
//! **A file's path written out is a link too** (Steven, 2026-11-25: "the
//! path URL should be clickable and similar to a URL show the URL and offer
//! me the option to open and copy"): a finished reply's absolute path — the
//! whole of an inline code span, or a bare one in a sentence — is projected
//! into the same link a citation is, so its card shows the path with *Open*
//! and *Copy*. A Windows drive or share path, `~/…`, `file://…`, and a Unix
//! path under a root a file lives in (`/home`, `/Users`, `/tmp`, …) count;
//! `/api/v1` in a sentence does not. Code blocks are left alone, and nothing
//! is linked while a reply is still arriving.

use std::{borrow::Cow, path::PathBuf};

const MARKER: &str = ":codex-file-citation{";
const LINK_PREFIX: &str = "koru-file-citation:";

pub(crate) fn project(markdown: &str, streaming: bool) -> Cow<'_, str> {
    let citations = markdown.contains(":codex-") || (streaming && markdown.contains(":cod"));
    let paths = !streaming && (markdown.contains('/') || markdown.contains('\\'));
    if !citations && !paths {
        return Cow::Borrowed(markdown);
    }
    let mut result = String::with_capacity(markdown.len());
    let mut rest = markdown;
    let mut fenced = false;
    while !rest.is_empty() {
        let (line, next) = match rest.find('\n') {
            Some(end) => (&rest[..=end], &rest[end + 1..]),
            None => (rest, ""),
        };
        if line.trim_start().starts_with("```") {
            fenced = !fenced;
            result.push_str(line);
        } else if fenced {
            result.push_str(line);
        } else {
            project_line(line, streaming, &mut result);
        }
        rest = next;
    }
    Cow::Owned(result)
}

fn project_line(line: &str, streaming: bool, result: &mut String) {
    let mut rest = line;
    while let Some(tick) = rest.find('`') {
        let (before, after) = rest.split_at(tick);
        project_prose(before, streaming, result);
        let ticks = after.bytes().take_while(|byte| *byte == b'`').count();
        let fence = &after[..ticks];
        let inside = &after[ticks..];
        // The span closes at the next run of exactly as many backticks.
        let Some(close) = closing_ticks(inside, ticks) else {
            result.push_str(after);
            return;
        };
        let content = &inside[..close];
        match (!streaming).then(|| local_path(content.trim())).flatten() {
            // A span that is a path, and only a path: the same code, now a
            // link to the file.
            Some(path) => {
                result.push('[');
                result.push_str(fence);
                result.push_str(content);
                result.push_str(fence);
                result.push_str("](");
                result.push_str(&encode_path(&path));
                result.push(')');
            }
            None => {
                result.push_str(fence);
                result.push_str(content);
                result.push_str(fence);
            }
        }
        rest = &inside[close + ticks..];
    }
    project_prose(rest, streaming, result);
}

/// Where a run of exactly `ticks` backticks starts in `text`.
fn closing_ticks(text: &str, ticks: usize) -> Option<usize> {
    let bytes = text.as_bytes();
    let mut at = 0;
    while at < bytes.len() {
        if bytes[at] == b'`' {
            let run = bytes[at..].iter().take_while(|byte| **byte == b'`').count();
            if run == ticks {
                return Some(at);
            }
            at += run;
        } else {
            at += 1;
        }
    }
    None
}

/// Prose with every bare local path in it made a link.
fn link_paths(text: &str, streaming: bool, result: &mut String) {
    if streaming {
        result.push_str(text);
        return;
    }
    let mut copied = 0;
    let mut at = 0;
    while at < text.len() {
        let starts = text.is_char_boundary(at) && path_may_start(text, at);
        if starts && let Some((len, path)) = bare_path(&text[at..]) {
            result.push_str(&text[copied..at]);
            result.push('[');
            result.push_str(&escape_path_label(&text[at..at + len]));
            result.push_str("](");
            result.push_str(&encode_path(&path));
            result.push(')');
            at += len;
            copied = at;
            continue;
        }
        at += text[at..].chars().next().map_or(1, char::len_utf8);
    }
    result.push_str(&text[copied..]);
}

/// A path starts at the start of the text, after a space, or after an
/// opening bracket that is not a Markdown link's destination.
fn path_may_start(text: &str, at: usize) -> bool {
    let before = &text[..at];
    match before.chars().next_back() {
        None => true,
        Some(c) if c.is_whitespace() => true,
        Some('(') => !before.ends_with("]("),
        Some(_) => false,
    }
}

/// The bare path at the start of `text`: its length as written, and the
/// path it names.
fn bare_path(text: &str) -> Option<(usize, String)> {
    let end = text
        .find(|c: char| {
            c.is_whitespace() || matches!(c, '"' | '\'' | '<' | '>' | '|' | '`' | ')' | ']' | '*')
        })
        .unwrap_or(text.len());
    let token = text[..end].trim_end_matches(['.', ',', ';', ':', '!', '?']);
    let path = local_path(token)?;
    Some((token.len(), path))
}

/// The roots a Unix file lives under, so a route such as `/api/v1` in a
/// sentence is not taken for one.
const UNIX_ROOTS: [&str; 13] = [
    "home", "Users", "tmp", "var", "etc", "opt", "mnt", "Volumes", "usr", "srv", "root", "private",
    "Library",
];

/// The absolute path `text` names, if it is one and nothing else.
fn local_path(text: &str) -> Option<String> {
    if text.is_empty() || text.contains(char::is_control) || text.contains('\n') {
        return None;
    }
    let bytes = text.as_bytes();
    // A drive: `C:\…` or `C:/…`, with something after the root.
    if bytes.len() > 3
        && bytes[0].is_ascii_alphabetic()
        && bytes[1] == b':'
        && matches!(bytes[2], b'/' | b'\\')
    {
        return Some(text.to_owned());
    }
    // A share: `\\server\share…`.
    if let Some(share) = text.strip_prefix("\\\\")
        && share.contains('\\')
        && !share.starts_with('\\')
    {
        return Some(text.to_owned());
    }
    if let Some(rest) = text.strip_prefix("~/").filter(|rest| !rest.is_empty()) {
        let home = std::env::var_os("HOME").or_else(|| std::env::var_os("USERPROFILE"))?;
        return Some(
            PathBuf::from(home)
                .join(rest)
                .to_string_lossy()
                .into_owned(),
        );
    }
    if let Some(rest) = text.strip_prefix("file://") {
        let rest = rest.strip_prefix("localhost").unwrap_or(rest);
        let decoded = percent_decoded(rest)?;
        // `file:///C:/…` names a drive.
        let path = match decoded.as_bytes() {
            [b'/', drive, b':', ..] if drive.is_ascii_alphabetic() => decoded[1..].to_owned(),
            _ => decoded,
        };
        return (is_absolute_path(&path) && path.len() > 1).then_some(path);
    }
    if let Some(rest) = text.strip_prefix('/') {
        let mut segments = rest.split('/');
        let first = segments.next()?;
        return (UNIX_ROOTS.contains(&first) && segments.next().is_some_and(|s| !s.is_empty()))
            .then(|| text.to_owned());
    }
    None
}

fn percent_decoded(text: &str) -> Option<String> {
    let bytes = text.as_bytes();
    let mut out = Vec::with_capacity(bytes.len());
    let mut at = 0;
    while at < bytes.len() {
        if bytes[at] == b'%' {
            let hex = std::str::from_utf8(bytes.get(at + 1..at + 3)?).ok()?;
            out.push(u8::from_str_radix(hex, 16).ok()?);
            at += 3;
        } else {
            out.push(bytes[at]);
            at += 1;
        }
    }
    String::from_utf8(out).ok()
}

/// A path as a link's words: every Markdown mark in it escaped, so a
/// backslash or an underscore reads as itself.
fn escape_path_label(path: &str) -> String {
    let mut out = String::with_capacity(path.len() + 8);
    for c in path.chars() {
        if c.is_ascii_punctuation() && !matches!(c, '/' | ':' | '.' | '-') {
            out.push('\\');
        }
        out.push(c);
    }
    out
}

fn project_prose(line: &str, streaming: bool, result: &mut String) {
    let mut rest = line;
    while let Some(start) = rest.find(MARKER) {
        link_paths(&rest[..start], streaming, result);
        let directive = &rest[start + MARKER.len()..];
        let Some(end) = directive_end(directive) else {
            if !streaming {
                result.push_str("[file citation]");
            }
            return;
        };
        let attributes = &directive[..end];
        let path = attribute(attributes, "path");
        let purpose = attribute(attributes, "purpose");
        let label = path
            .as_deref()
            .and_then(|path| path.rsplit(['/', '\\']).next())
            .filter(|name| !name.is_empty())
            .unwrap_or("file");
        let kind = if purpose.as_deref() == Some("output") {
            "File"
        } else {
            "Source"
        };
        let locator = attribute(attributes, "page_number")
            .map(|page| format!(", p. {page}"))
            .or_else(|| attribute(attributes, "sheet").map(|sheet| format!(", {sheet}")))
            .unwrap_or_default();
        let title = format!("{kind}: {label}{locator}");
        if streaming {
            result.push_str(&title);
        } else if let Some(path) = path.as_deref().filter(|path| is_absolute_path(path)) {
            result.push('[');
            result.push_str(&escape_label(&title));
            result.push_str("](");
            result.push_str(&encode_path(&path));
            result.push(')');
        } else if let Some(url) = path
            .as_deref()
            .filter(|path| path.starts_with("https://") || path.starts_with("http://"))
        {
            result.push('[');
            result.push_str(&escape_label(&title));
            result.push_str("](");
            result.push_str(&url);
            result.push(')');
        } else {
            result.push_str(&title);
        }
        rest = &directive[end + 1..];
    }
    if streaming
        && let Some(start) = rest.rfind(":cod")
        && MARKER.starts_with(&rest[start..].trim_end_matches('\n'))
    {
        result.push_str(&rest[..start]);
        return;
    }
    link_paths(rest, streaming, result);
}

fn attribute(input: &str, name: &str) -> Option<String> {
    let bytes = input.as_bytes();
    let mut at = 0;
    while at < bytes.len() {
        while at < bytes.len() && bytes[at].is_ascii_whitespace() {
            at += 1;
        }
        let start = at;
        while at < bytes.len() && (bytes[at].is_ascii_alphanumeric() || bytes[at] == b'_') {
            at += 1;
        }
        if start == at || bytes.get(at) != Some(&b'=') || bytes.get(at + 1) != Some(&b'"') {
            break;
        }
        let key = &input[start..at];
        at += 2;
        let mut value = String::new();
        while at < bytes.len() {
            match bytes[at] {
                b'"' => {
                    at += 1;
                    break;
                }
                b'\\' if bytes.get(at + 1) == Some(&b'"') => {
                    value.push('"');
                    at += 2;
                }
                b'\\' if bytes.get(at + 1) == Some(&b'\\') => {
                    value.push('\\');
                    at += 2;
                }
                _ => {
                    let character = input[at..].chars().next()?;
                    value.push(character);
                    at += character.len_utf8();
                }
            }
        }
        if key == name {
            return Some(value);
        }
    }
    None
}

fn directive_end(input: &str) -> Option<usize> {
    let bytes = input.as_bytes();
    let mut quoted = false;
    let mut at = 0;
    while at < bytes.len() {
        match bytes[at] {
            b'\\' if quoted && matches!(bytes.get(at + 1), Some(b'"' | b'\\')) => at += 2,
            b'"' => {
                quoted = !quoted;
                at += 1;
            }
            b'}' if !quoted => return Some(at),
            _ => at += 1,
        }
    }
    None
}

fn escape_label(label: &str) -> String {
    label
        .replace('\\', "\\\\")
        .replace('[', "\\[")
        .replace(']', "\\]")
}

fn encode_path(path: &str) -> String {
    let mut url = String::from(LINK_PREFIX);
    for byte in path.bytes() {
        use std::fmt::Write;
        let _ = write!(url, "{byte:02x}");
    }
    url
}

pub(crate) fn path_from_link(url: &str) -> Option<PathBuf> {
    let hex = url.strip_prefix(LINK_PREFIX)?;
    if hex.len() % 2 != 0 || hex.len() > 32_768 {
        return None;
    }
    let bytes = hex
        .as_bytes()
        .chunks_exact(2)
        .map(|pair| u8::from_str_radix(std::str::from_utf8(pair).ok()?, 16).ok())
        .collect::<Option<Vec<_>>>()?;
    let path = String::from_utf8(bytes).ok()?;
    is_absolute_path(&path).then(|| PathBuf::from(path))
}

fn is_absolute_path(path: &str) -> bool {
    let bytes = path.as_bytes();
    PathBuf::from(path).is_absolute()
        || path.starts_with('/')
        || (bytes.len() >= 3
            && bytes[0].is_ascii_alphabetic()
            && bytes[1] == b':'
            && matches!(bytes[2], b'/' | b'\\'))
        || path.starts_with("\\\\")
}

pub(crate) fn address_for_card(url: &str) -> String {
    path_from_link(url)
        .map(|path| path.to_string_lossy().into_owned())
        .unwrap_or_else(|| url.to_owned())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn projects_an_inline_windows_source_with_a_clickable_path() {
        let source = "See :codex-file-citation{path=\"C:/Users/Ada/Staff Letter.pdf\" purpose=\"source\"} for details.";
        let shown = project(source, false);
        assert!(shown.starts_with("See [Source: Staff Letter.pdf](koru-file-citation:"));
        let url = shown.split("](").nth(1).unwrap().split(')').next().unwrap();
        assert_eq!(
            path_from_link(url),
            Some(PathBuf::from("C:/Users/Ada/Staff Letter.pdf"))
        );
    }

    #[test]
    fn streaming_hides_incomplete_marker_and_preserves_fenced_examples() {
        assert_eq!(
            project("Answer :codex-file-citation{path=\"C:/partial", true),
            "Answer "
        );
        let example = "```text\n:codex-file-citation{path=\"C:/file\" purpose=\"source\"}\n```";
        assert_eq!(project(example, false), example);
        assert_eq!(project("Answer :codex-file-citati", true), "Answer ");
        let inline = "Here is `:codex-file-citation{path=\"C:/file\"}`.";
        assert_eq!(project(inline, false), inline);
    }

    #[test]
    fn names_output_and_locator_without_opening_a_web_address_as_a_file() {
        let source = ":codex-file-citation{path=\"https://docs.example/x\" purpose=\"output\" page_number=\"4\"}";
        assert_eq!(
            project(source, false),
            "[File: x, p. 4](https://docs.example/x)"
        );
    }

    #[test]
    fn a_brace_and_backslashes_in_a_quoted_path_do_not_end_the_citation() {
        let source =
            r#":codex-file-citation{path="C:\\Files\\{draft}\\letter.txt" purpose="source"}"#;
        let shown = project(source, false);
        assert!(shown.starts_with("[Source: letter.txt](koru-file-citation:"));
        let url = shown.split("](").nth(1).unwrap().split(')').next().unwrap();
        assert_eq!(
            path_from_link(url),
            Some(PathBuf::from(r"C:\Files\{draft}\letter.txt"))
        );
    }

    fn link_of(shown: &str) -> Option<PathBuf> {
        let url = shown.split("](").nth(1)?.split(')').next()?;
        path_from_link(url)
    }

    /// **A path written out is a link** (2026-11-25): the whole of a code
    /// span keeps its code look and links to the file.
    #[test]
    fn a_code_span_that_is_a_path_links_to_the_file() {
        let source =
            r"Saved to `D:\projects\koru-agents\scout\linkedin\2026-11-25-desktop-apps.png`";
        let shown = project(source, false);
        assert!(
            shown.starts_with(r"Saved to [`D:\projects\koru-agents"),
            "{shown}"
        );
        assert_eq!(
            link_of(&shown),
            Some(PathBuf::from(
                r"D:\projects\koru-agents\scout\linkedin\2026-11-25-desktop-apps.png"
            ))
        );
        // Parsed, it is one link whose words are the path in code.
        let blocks = koru_import_markdown::parse(&shown);
        let koru_import_markdown::Block::Text(block) = &blocks[0] else {
            panic!()
        };
        assert_eq!(
            block.text,
            r"Saved to D:\projects\koru-agents\scout\linkedin\2026-11-25-desktop-apps.png"
        );
        assert_eq!(block.links.len(), 1);
        assert!(block.runs.iter().any(|run| run.marks.code));
    }

    #[test]
    fn a_bare_path_in_a_sentence_links_and_its_full_stop_does_not() {
        let shown = project(r"It is at C:\Users\Ada\my_draft.png. Look.", false);
        assert_eq!(
            link_of(&shown),
            Some(PathBuf::from(r"C:\Users\Ada\my_draft.png"))
        );
        let blocks = koru_import_markdown::parse(&shown);
        let koru_import_markdown::Block::Text(block) = &blocks[0] else {
            panic!()
        };
        assert_eq!(block.text, r"It is at C:\Users\Ada\my_draft.png. Look.");
        let unix = project("Logs go to /home/ada/logs/run.txt", false);
        assert_eq!(
            link_of(&unix),
            Some(PathBuf::from("/home/ada/logs/run.txt"))
        );
        let share = project(r"On \\nas\photos\a.jpg", false);
        assert_eq!(link_of(&share), Some(PathBuf::from(r"\\nas\photos\a.jpg")));
        let file = project("Open file:///C:/My%20Files/a.png", false);
        assert_eq!(link_of(&file), Some(PathBuf::from("C:/My Files/a.png")));
    }

    #[test]
    fn what_is_not_a_file_path_stays_as_written() {
        for source in [
            "Call /api/v1/items and/or `/api/v1`",
            "A [named link](https://example.com/a/b) and https://example.com/c",
            "A [doc](/home/ada/a.txt) keeps its own words",
            "```text\nC:\\Users\\Ada\\a.png\n```",
            "Ratio 3/4 and C: drive",
            "`C:\\` alone",
        ] {
            assert_eq!(project(source, false), source, "{source}");
        }
        assert_eq!(
            project(r"Saved to `D:\a\b.png`", true),
            r"Saved to `D:\a\b.png`",
            "nothing while it arrives"
        );
    }

    #[test]
    fn a_posix_path_is_preserved_when_the_chat_moves_between_desktops() {
        let shown = project(
            ":codex-file-citation{path=\"/home/ada/report.txt\" purpose=\"source\"}",
            false,
        );
        let url = shown.split("](").nth(1).unwrap().split(')').next().unwrap();
        assert_eq!(
            path_from_link(url),
            Some(PathBuf::from("/home/ada/report.txt"))
        );
    }
}
