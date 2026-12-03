// SPDX-License-Identifier: MPL-2.0

use super::*;

/// **An agent's path stays inside the folder**: names joined by `/` (or `\`),
/// `.` ignored, and nothing that climbs out or names a drive or a root.
#[test]
fn a_path_is_relative_to_the_folder_and_never_leaves_it() {
    let ok = relative_path("docs/guide/README.md").unwrap();
    assert_eq!(relative_text(&ok), "docs/guide/README.md");
    assert_eq!(
        relative_text(&relative_path(r"docs\guide").unwrap()),
        "docs/guide"
    );
    assert_eq!(relative_text(&relative_path("./docs/").unwrap()), "docs");
    assert_eq!(relative_text(&relative_path("").unwrap()), "");
    for bad in ["../secret", "docs/../../x", "C:", "C:/Windows", ".."] {
        assert!(relative_path(bad).is_err(), "{bad} must be refused");
    }
}

/// A folder's place reads as a person writes it, without Windows' long-path
/// prefix, and its name is its last part.
#[test]
fn a_folder_is_named_and_placed_as_a_person_reads_it() {
    assert_eq!(
        shown(Path::new(r"\\?\D:\projects\koru-docs")),
        r"D:\projects\koru-docs"
    );
    assert_eq!(shown(Path::new(r"\\?\UNC\server\share")), r"\\server\share");
    assert_eq!(folder_name(Path::new("/home/me/notes")), "notes");
}

/// The four tools are a toolset of their own, so a host can leave folders
/// on disk out with `--toolsets`.
#[test]
fn the_folder_tools_are_the_folders_toolset() {
    for name in NAMES {
        assert_eq!(
            crate::toolsets::Toolset::of(name),
            Some(crate::toolsets::Toolset::Folders),
            "{name}"
        );
    }
}
