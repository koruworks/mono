# Parley 0.11.1: preserve CRLF as one hard break

The plain-text file editor keeps raw UTF-8 separators so editing and undo cannot
normalize untouched files. Parley's mandatory-break analysis marked both the
boundary inside CRLF and the boundary after it mandatory. A two-line file thus
rendered as three lines, although its byte buffer and selection offsets survived.

This patch implements the CR × LF exception (Unicode line-breaking rule LB5)
when promoting the previous character's mandatory-break property, and suppresses
the CR cluster's explicit break in both line-breaking loops when the next logical
cluster is LF. The LF still ends the line. It retains
the original text and every byte offset. Lone CR, lone LF, and other mandatory
separators keep their existing behavior. No editor or stored format changes.

The opt-in `cargo run -p koru-ui --example notepad_probe` checks equivalent line
geometry for CRLF/LF/CR, byte-based selection, replacement and backspace with
real fonts, and reports bounded file editing/drawing timings. Pure FileText tests
cover BOM, mixed-separator round trips and limits; TextArea boundary tests cover
refused edits and preserved undo history without font-file reads.

The crate is fetched and checksum verified by `fetch-third-party.*`; only this
patch is committed. Its license is Apache-2.0 OR MIT, matching upstream. Remove
the patch when an upstream release fixes the mandatory-break analysis and the
probe passes without it.
