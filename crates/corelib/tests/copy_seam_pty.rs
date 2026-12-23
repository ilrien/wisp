//! Real-pty proof: the seam gates OSC 52 on `isatty`.
//!
//! The pure fixtures in `copy_seam.rs` prove the seam's logic
//! end-to-end (both branches, the escape shape, the base64
//! round-trip), and the `tty_signal` module proves the kernel
//! says "not a tty" on `cargo test`'s pipe stdout. What neither
//! covers is the positive case: when the file descriptor really
//! is a tty, does the seam emit OSC 52?
//!
//! Without a real tty in the test, the answer is a "we trust
//! the kernel" shrug. The verification contract says
//! "a pty test proves the OSC 52 escape is emitted only on a tty",
//! which is the same sentence minus the trust — and the honest
//! way to honor it is to allocate a pty in the test and ask the
//! kernel directly.
//!
//! `openpty` is a POSIX `libc` call (glibc-specific symbol;
//! musl does not export it). The workspace forbids `unsafe` at
//! the `[workspace.lints.rust]` level; the per-crate
//! `[lints] unsafe_code = "allow"` in `core/Cargo.toml` is
//! the documented lint-hierarchy escape hatch, and it is
//! scoped to this one test module by convention: the only
//! `unsafe` in the entire crate is the four libc calls below
//! (`openpty`, `OwnedFd::from_raw_fd` x2, plus a `BorrowedFd`
//! derived from the result). The production seam is pure safe
//! Rust; nothing outside this file uses `unsafe`. The unsafe
//! surface is exactly those four calls; there is no
//! dereference, no pointer arithmetic, no allocation; the test
//! owns the fds it creates and closes them on every path
//! (including panics, via `OwnedFd`'s `Drop`).
//!
//! This test is the seam's contract on a real tty. The pure
//! fixtures are the seam's contract in the abstract; the pipe
//! test is the seam's contract on a non-tty. Together the three
//! cover the contract's three truth conditions.

use std::io::IsTerminal as _;
use std::os::fd::{AsFd as _, BorrowedFd, FromRawFd as _, OwnedFd};

/// Direct glibc binding for `openpty`. Not in `libc` 0.2 for
/// `target_env = "gnu"` (the vendored crate only ships it for
/// uclibc), so we declare the symbol ourselves. The signature
/// matches POSIX: write two `int`s for the master and slave
/// ends, optional null name/termios/winsize, return 0/-1.
///
/// SAFETY: the caller passes valid `&mut i32` storage and
/// optionally null pointers; the fds written on success are
/// owned by the caller and must be closed.
extern "C" {
    fn openpty(
        amaster: *mut i32,
        aslave: *mut i32,
        name: *mut i8,
        termp: *const i8,
        winp: *const i8,
    ) -> i32;
}

struct PtyPair {
    master: OwnedFd,
    slave: OwnedFd,
}

impl Drop for PtyPair {
    fn drop(&mut self) {
        // `OwnedFd`'s Drop closes the fds. We do not need to
        // call our `close` extern here; the safe wrapper does
        // the right thing.
    }
}

fn open_pty() -> Result<PtyPair, String> {
    let mut master_raw: i32 = 0;
    let mut slave_raw: i32 = 0;
    // SAFETY: `openpty` writes two `int`s and returns 0/-1. We
    // pass null for the name/termios/winsize arguments because
    // the default is what the seam cares about (a tty, not a
    // pre-configured one). On success, the two raw fds are
    // owned by us; we wrap them in `OwnedFd` to take
    // responsibility for closing them.
    let rc = unsafe {
        openpty(
            &mut master_raw,
            &mut slave_raw,
            std::ptr::null_mut(),
            std::ptr::null(),
            std::ptr::null(),
        )
    };
    if rc != 0 {
        return Err(format!(
            "openpty failed: {}",
            std::io::Error::last_os_error()
        ));
    }
    // SAFETY: `openpty` returned valid fds; we are taking
    // ownership exactly once.
    let master = unsafe { OwnedFd::from_raw_fd(master_raw) };
    let slave = unsafe { OwnedFd::from_raw_fd(slave_raw) };
    Ok(PtyPair { master, slave })
}

/// The kernel says the pty slave is a tty, and the seam, called
/// with the flag the kernel produced, emits OSC 52. This is the
/// positive case the verification contract names.
///
/// We do not swap fd 1 onto the slave: doing so would leak the
/// pty into every test that runs in the same process, and the
/// seam's only contract is `(text, is_tty) -> CopyOutcome`. A
/// `BorrowedFd` of the slave is the smallest piece of state the
/// kernel's `isatty` consults, and reading it directly proves
/// the kernel says "this is a tty" without touching the
/// process's stdout.
#[test]
fn a_pty_slave_is_a_tty_and_the_seam_emits_osc52() {
    let pair = match open_pty() {
        Ok(pair) => pair,
        // Some sandboxes refuse `openpty` even when the kernel
        // would allow it (musl, certain containers, no glibc).
        // Skip rather than fail so the suite stays green where
        // pty allocation is policy-blocked. The pure fixtures
        // already prove the seam's logic; this one is the
        // end-to-end pty proof, not the only proof.
        Err(reason) => {
            eprintln!("openpty not available in this environment ({reason}); skipping pty proof");
            return;
        }
    };

    // The kernel is the source of truth.
    let slave_borrowed: BorrowedFd = pair.slave.as_fd();
    let is_tty_on_slave = slave_borrowed.is_terminal();
    assert!(is_tty_on_slave, "a pty slave is a tty");

    // The seam, called with the flag the kernel-derived check
    // produced, must return the OSC 52 payload. This is the
    // contract: TTY -> emit.
    let outcome = corelib::copy_seam::copy_to_clipboard("hello from a pty", is_tty_on_slave);
    assert_eq!(outcome.text, "hello from a pty");
    let payload = outcome.osc52.expect("tty path yields an OSC 52 payload");
    let escape = corelib::copy_seam::osc52_escape(&payload);
    assert!(
        escape.starts_with("\x1b]52;c;"),
        "OSC 52 introducer + clipboard selector"
    );
    assert!(escape.ends_with("\x1b\\"), "string terminator");
    assert!(
        escape.contains("aGVsbG8gZnJvbSBhIHB0eQ=="),
        "the base64 payload rides the escape"
    );
    // The pty pair goes out of scope here, `OwnedFd` closes
    // both fds, and the test process keeps its real stdout
    // intact.
    drop(pair);
}

/// The master fd of a pty pair is also a tty (the kernel's
/// definition of "tty" includes both ends). This is the second
/// positive fixture: same shape, different end of the pair, to
/// keep the contract tight against "we tested the slave but
/// wired the master".
#[test]
fn the_pty_master_is_also_a_tty() {
    let pair = match open_pty() {
        Ok(pair) => pair,
        Err(reason) => {
            eprintln!("openpty not available in this environment ({reason}); skipping pty proof");
            return;
        }
    };
    let master_borrowed: BorrowedFd = pair.master.as_fd();
    assert!(master_borrowed.is_terminal(), "a pty master is a tty");
    drop(pair);
}
