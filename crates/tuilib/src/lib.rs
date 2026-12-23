//! Thin, pixels-only terminal surface for Wisp.
//!
//! The crate owns layout, rendering and terminal lifecycle, and nothing
//! else. Every durable fact — journal, segments, quota, provider,
//! dispatch — stays behind the frontend host contract, so this crate
//! cannot become a second source of truth for anything. It renders the
//! same `frontend::view::SessionView` the RPC surface projects, which is
//! why parity between the two is a test rather than a hope.
//!
//! Contract: `docs/design/tui-chat-v0.md`, `docs/design/tui-read-v0.md`.

pub mod layout;
pub mod markdown;
pub mod render;
pub(crate) mod start;
pub mod styles;
pub mod term;

/// Test-only counters for the work a frame does, so that "bounded" is
/// measured rather than asserted.
///
/// A counting global allocator would be the direct instrument, and this
/// crate cannot have one: the workspace forbids `unsafe`. These sit on the
/// two operations the objective names — building styled rows, and counting
/// a line's rows — which is what the fixture below reads.
///
/// Thread-local because the test binary runs fixtures in parallel and a
/// shared counter would make every one of them measure the others.
#[cfg(test)]
pub(crate) mod test_counting {
    use std::cell::Cell;

    thread_local! {
        static ARMED: Cell<bool> = const { Cell::new(false) };
        static ROWS_BUILT: Cell<usize> = const { Cell::new(0) };
        static LINES_COUNTED: Cell<usize> = const { Cell::new(0) };
    }

    /// `count` styled rows were built by the renderer.
    pub(crate) fn note_rows(count: usize) {
        if ARMED.with(|armed| armed.get()) {
            ROWS_BUILT.with(|rows| rows.set(rows.get() + count));
        }
    }

    /// One line was wrapped to find out how many rows it occupies.
    pub(crate) fn note_count() {
        if ARMED.with(|armed| armed.get()) {
            LINES_COUNTED.with(|lines| lines.set(lines.get() + 1));
        }
    }

    /// Start counting, from zero.
    pub(crate) fn arm() {
        ROWS_BUILT.with(|rows| rows.set(0));
        LINES_COUNTED.with(|lines| lines.set(0));
        ARMED.with(|armed| armed.set(true));
    }

    /// `(styled rows built, lines counted)` since [`arm`], and stop.
    pub(crate) fn taken() -> (usize, usize) {
        let taken = (
            ROWS_BUILT.with(|rows| rows.get()),
            LINES_COUNTED.with(|lines| lines.get()),
        );
        ARMED.with(|armed| armed.set(false));
        taken
    }
}
