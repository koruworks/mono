// SPDX-License-Identifier: MPL-2.0

//! What an agent is told about writing an app: one source, for every road
//! that reaches an agent.
//!
//! It is two texts put together: a short author guide (`guide/AUTHOR.md`),
//! which answers what the declarations leave open, and the declarations
//! themselves (`examples/fronds/koru-frond.d.ts`), which a test in the
//! script engine's crate holds to the code. The guide names the blocks from
//! [`BLOCKS`], and that same test holds the list to the engine's node set.
//!
//! **Here, and not beside the script engine**, so that the AI server can
//! carry the text without carrying QuickJS.

/// Everything an app can be made of, as the declarations and the engine's
/// `Node` call them.
pub const BLOCKS: [&str; 15] = [
    "Column",
    "Row",
    "Box",
    "Spacer",
    "Divider",
    "Text",
    "Icon",
    "Badge",
    "Button",
    "Input",
    "VirtualList",
    "Split",
    "Scroll",
    "TabStrip",
    "HostSlot",
];

const AUTHOR: &str = include_str!("guide/AUTHOR.md");
const DECLARATIONS: &str = include_str!("../../../examples/fronds/koru-frond.d.ts");

/// The whole text: the guide, then every element, event and `koru`
/// function.
pub fn instructions() -> String {
    let blocks: Vec<String> = BLOCKS.iter().map(|block| format!("`{block}`")).collect();
    let mut text = AUTHOR.replace("{{BLOCKS}}", &blocks.join(", "));
    text.push_str("\n## Every block, event and `koru` function\n\n```ts\n");
    text.push_str(DECLARATIONS);
    text.push_str("```\n");
    text
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_text_is_the_guide_and_the_declarations() {
        let text = instructions();
        assert!(text.starts_with("# Writing a Koru app"));
        assert!(!text.contains("{{"), "a place left unfilled");
        for block in BLOCKS {
            assert!(text.contains(&format!("`{block}`")), "{block} is not named");
            assert!(
                DECLARATIONS.contains(&format!("interface {block} ")),
                "{block} is not declared"
            );
        }
        assert!(text.contains("export type Node ="));
        // An agent reads all of it with every message.
        assert!(text.len() < 20 * 1024, "{} bytes", text.len());
    }

    /// An app may be in a tab of Koru, so the guide never sends a person to
    /// *Classic Koru*.
    #[test]
    fn the_guide_says_koru() {
        assert!(!AUTHOR.contains("Classic Koru"));
        assert!(!AUTHOR.contains("--frond"));
    }

    /// Each gap the trial found (`TRIAL.md`, 3) has its answer.
    #[test]
    fn every_gap_the_trial_found_is_answered() {
        for answer in [
            "works in `init` and in `onEvent`",
            "while no editor is on screen",
            "`source:\n  \"command\"`",
            "*Nothing open*",
            "A page can hold pages",
            "`Date` works",
            "There is no timer",
            "take the room that is left",
            "sends no `input` event",
            "Without `locales/`",
            "read or change a task",
            "draws its own heading",
            "Look a folder up by its name",
        ] {
            assert!(AUTHOR.contains(answer), "no answer: {answer}");
        }
    }

    #[test]
    fn the_icons_an_app_can_have_are_the_declared_ones() {
        let from = DECLARATIONS.find("export type IconName =").unwrap();
        let said = &DECLARATIONS[from..];
        let said = &said[..said.find(';').unwrap()];
        let declared: Vec<&str> = said.split('"').skip(1).step_by(2).collect();
        assert_eq!(declared, crate::ICONS);
    }
}
