// SPDX-License-Identifier: MPL-2.0

//! The engine a Frond runs in: QuickJS-NG through `rquickjs`, and nothing that
//! knows about a window, a Store or how anything is drawn.
//!
//! `rquickjs` is sealed in here. No type of it crosses the public API, so the
//! engine can be replaced without touching the desktop.

use rquickjs::{Context, Runtime};

/// Start an engine, run one script in it, and hand back what it computed (12).
///
/// The compile gate for the phones checks this crate; this is what it compiles.
pub fn engine_probe() -> Result<i32, String> {
    let runtime = Runtime::new().map_err(|error| error.to_string())?;
    let context = Context::full(&runtime).map_err(|error| error.to_string())?;
    context
        .with(|ctx| ctx.eval::<i32, _>("[1, 2, 3].map((n) => n * 2).reduce((a, b) => a + b, 0)"))
        .map_err(|error| error.to_string())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_engine_builds_and_runs() {
        assert_eq!(engine_probe(), Ok(12));
    }
}
