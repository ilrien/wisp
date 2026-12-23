//! EVE-42 gate: host-call and resource failure behavior.
//!
//! Blocked imports, invalid guests, memory caps, cancellation races,
//! bounded log flooding, and instantiate/dispose churn. Same rules as
//! the conformance suite: thread scopes only, no sleeps, no network.

use pluginwasm::{WasmError, WasmHost, WasmLimits};
use std::collections::HashSet;
use wasm_encoder::{
    Component, ComponentImportSection, ComponentTypeRef, ComponentTypeSection, ComponentValType,
};

const GUEST: &[u8] = include_bytes!(concat!(env!("OUT_DIR"), "/wisp-guest-fixture.wasm"));

fn grants(methods: &[&str]) -> HashSet<String> {
    methods.iter().map(|m| m.to_string()).collect()
}

fn open(methods: &[&str], limits: WasmLimits) -> WasmHost {
    WasmHost::new(GUEST, limits, grants(methods)).expect("fixture component loads")
}

/// A component importing a capability the host never defines. The
/// linker only knows `host-log`, so instantiation must refuse it.
fn blocked_import_component() -> Vec<u8> {
    let mut component = Component::new();
    let mut types = ComponentTypeSection::new();
    types
        .function()
        .params::<Vec<(&str, ComponentValType)>, ComponentValType>(Vec::new())
        .result(None);
    component.section(&types);
    let mut imports = ComponentImportSection::new();
    imports.import("unprovided-capability", ComponentTypeRef::Func(0));
    component.section(&imports);
    component.finish()
}

/// A valid component that exports nothing the host can call.
fn empty_component() -> Vec<u8> {
    Component::new().finish()
}

/// A valid core module — but not a component.
fn core_module_bytes() -> Vec<u8> {
    vec![0x00, 0x61, 0x73, 0x6d, 0x01, 0x00, 0x00, 0x00]
}

/// Blocked host calls: components importing anything but `host-log`
/// fail at spawn, after validation already accepted the bytes.
#[test]
fn blocked_import_refused_at_spawn() {
    let bytes = blocked_import_component();
    let host = WasmHost::new(&bytes, WasmLimits::default(), grants(&["echo"]))
        .expect("structurally valid component passes load");
    let err = host.spawn().unwrap_err();
    assert!(
        matches!(err, WasmError::BadComponent(_)),
        "unprovided import refused: {err:?}"
    );
}

/// Invalid guests: a component with no invoke export, a core module,
/// and garbage bytes all fail — the first two at spawn, garbage at
/// load. Nothing reaches a store.
#[test]
fn instantiation_fuel_is_finite_before_guest_handle_exists() {
    let limits = WasmLimits {
        fuel_per_instantiation: 1,
        ..WasmLimits::default()
    };
    let host = open(&["echo"], limits);
    let err = host.spawn().unwrap_err();
    assert!(
        matches!(err, WasmError::FuelExhausted | WasmError::BadComponent(_)),
        "instantiation uses its finite lifecycle budget: {err:?}"
    );
}

#[test]
fn invalid_guests_refused() {
    let no_export = WasmHost::new(&empty_component(), WasmLimits::default(), grants(&["echo"]))
        .expect("empty component passes load");
    assert!(
        matches!(no_export.spawn(), Err(WasmError::BadComponent(_))),
        "component without invoke export refused at spawn"
    );

    assert!(
        matches!(
            WasmHost::new(&core_module_bytes(), WasmLimits::default(), grants(&[])),
            Err(WasmError::BadComponent(_))
        ),
        "core module refused at load"
    );
}

/// Memory limits: growth past the cap traps into `OutOfMemory` with
/// the request and cap attached; growth within the cap succeeds.
/// (dlmalloc grabs large segments, so the fitting case runs under a
/// generous cap — the exact request size is allocator policy, the
/// denial boundary is the host's.)
#[test]
fn memory_cap_enforced() {
    let deny_limits = WasmLimits {
        fuel_per_call: u64::MAX,
        epoch_ticks: u64::MAX,
        max_memory_bytes: 16 << 20,
        ..WasmLimits::default()
    };
    let deny_host = open(&["hog"], deny_limits);
    let mut deny_guest = deny_host.spawn().expect("instantiates");

    let cap = 16 << 20;
    match deny_guest.call("hog", &(64u64 << 20).to_le_bytes()) {
        Err(WasmError::OutOfMemory {
            requested,
            cap: got,
        }) => {
            assert_eq!(got, cap, "cap attached");
            assert!(
                requested > cap,
                "denied request exceeds the cap: {requested} > {cap}"
            );
        }
        other => panic!("64 MiB hog denied under a 16 MiB cap, got: {other:?}"),
    }

    let fit_limits = WasmLimits {
        fuel_per_call: u64::MAX,
        epoch_ticks: u64::MAX,
        max_memory_bytes: 256 << 20,
        ..WasmLimits::default()
    };
    let fit_host = open(&["hog"], fit_limits);
    let mut fit_guest = fit_host.spawn().expect("instantiates");
    assert_eq!(
        fit_guest
            .call("hog", &(1u64 << 20).to_le_bytes())
            .expect("1 MiB hog fits"),
        b"hogged".to_vec()
    );
}

/// Cancellation generations: a cancel with no in-flight call is a
/// harmless no-op, and calls after it start fresh — before or after
/// a completed call alike.
#[test]
fn cancel_without_inflight_call_is_noop() {
    let host = open(&["echo"], WasmLimits::default());
    let guest = host.spawn().expect("instantiates");
    let canceller = guest.canceller();
    assert!(!canceller.try_cancel(), "idle cancellation is not fired");
    guest.cancel();
    guest.cancel();
    guest.cancel();
    let mut guest = guest;
    assert_eq!(
        guest
            .call("echo", b"fresh")
            .expect("post-cancel call works"),
        b"fresh".to_vec()
    );
    assert!(!canceller.try_cancel(), "a completed call is not in flight");
    guest.cancel();
    assert_eq!(
        guest
            .call("echo", b"again")
            .expect("call after cancel works"),
        b"again".to_vec()
    );
    assert!(!canceller.try_cancel(), "the next completed call is idle");
}

/// Cancellation broadcast: a supervisor hammering `cancel_all`
/// until the call returns must trap the infinite `block` loop.
/// No timing assumption: pre-entry broadcasts are harmless
/// no-ops, and the first broadcast after entry crosses the
/// 100-tick deadline.
#[test]
fn cancel_all_broadcast_traps_inflight() {
    let limits = WasmLimits {
        fuel_per_call: u64::MAX,
        epoch_ticks: 100,
        ..WasmLimits::default()
    };
    let host = open(&["block"], limits);
    let mut guest = host.spawn().expect("instantiates");
    let done = std::sync::Arc::new(std::sync::atomic::AtomicBool::new(false));
    std::thread::scope(|scope| {
        scope.spawn(|| {
            while !done.load(std::sync::atomic::Ordering::SeqCst) {
                host.cancel_all();
            }
        });
        let outcome = guest.call("block", b"");
        done.store(true, std::sync::atomic::Ordering::SeqCst);
        assert_eq!(outcome.unwrap_err(), WasmError::Cancelled);
    });
}

/// Regression guard for the default epoch-cancellation contract.
///
/// The default epoch deadline is one tick, so one cancellation
/// accepted while the call is in flight must interrupt it. The
/// previous test hammered cancellation from a worker while also
/// relying on the default finite fuel budget; under scheduler
/// contention the worker could miss the whole budget and report
/// `FuelExhausted` instead. `try_cancel` makes the test wait for an
/// accepted in-flight request, and a larger finite fuel budget keeps
/// a broken deadline bounded without racing normal scheduling.
#[test]
fn one_cancel_traps_inflight_with_default_epoch() {
    let defaults = WasmLimits::default();
    assert_eq!(defaults.epoch_ticks, 1, "the default is one cancel away");
    let limits = WasmLimits {
        fuel_per_call: 1 << 30,
        ..defaults
    };
    let host = open(&["block"], limits);
    let guest = host.spawn().expect("instantiates");
    let canceller = guest.canceller();
    assert!(!canceller.try_cancel(), "the idle guest is not cancelled");

    std::thread::scope(|scope| {
        let call = scope.spawn(move || {
            let mut guest = guest;
            guest.call("block", b"")
        });
        let sent = loop {
            if canceller.try_cancel() {
                break true;
            }
            if call.is_finished() {
                break false;
            }
            std::thread::yield_now();
        };
        let outcome = call.join().expect("guest call thread does not panic");
        assert!(
            sent,
            "the call ended before a cancellation was accepted: {outcome:?}"
        );
        assert_eq!(outcome.unwrap_err(), WasmError::Cancelled);
    });
}

/// Cancellation race: four supervisor threads hammering cloned
/// cancellers until the call returns — the outcome is still
/// exactly `Cancelled`, never a hang and never a misclassified
/// guest bug.
#[test]
fn concurrent_cancellers_race() {
    let limits = WasmLimits {
        fuel_per_call: u64::MAX,
        epoch_ticks: 1,
        ..WasmLimits::default()
    };
    let host = open(&["block"], limits);
    let mut guest = host.spawn().expect("instantiates");
    let done = std::sync::Arc::new(std::sync::atomic::AtomicBool::new(false));
    std::thread::scope(|scope| {
        for _ in 0..4 {
            let canceller = guest.canceller();
            let done = std::sync::Arc::clone(&done);
            scope.spawn(move || {
                while !done.load(std::sync::atomic::Ordering::SeqCst) {
                    canceller.cancel();
                }
            });
        }
        let outcome = guest.call("block", b"");
        done.store(true, std::sync::atomic::Ordering::SeqCst);
        assert_eq!(outcome.unwrap_err(), WasmError::Cancelled);
    });
}

/// Cancellation scoping: one guest's handle never traps a sibling
/// guest's in-flight call on the same host.
///
/// The engine epoch is host-wide, so an unconditional bump would
/// trap every armed guest. The single-flight gate plus the owner
/// flag scope each bump to its owner's call: hammering guest B's
/// handle while guest A blocks in `block` must leave A blocked
/// (the loop runs to its cap with `done` unset), and only A's own
/// handle traps A.
///
/// No timing assumption in the passing direction: on the scoped
/// code every B-cancel is a no-op (B never arms), so the hammer
/// loop always reaches its cap with A still blocked. On the old
/// unconditional-bump code the first post-entry bump traps A and
/// the cap assertion fails — the entered-handshake keeps the
/// hammer from racing call entry.
#[test]
fn cancel_is_scoped_to_the_owning_guest() {
    use std::sync::atomic::{AtomicBool, Ordering};
    use std::sync::Arc;

    let limits = WasmLimits {
        fuel_per_call: u64::MAX,
        epoch_ticks: 1,
        ..WasmLimits::default()
    };
    let host = open(&["block"], limits);
    let mut guest_a = host.spawn().expect("instantiates A");
    let guest_b = host.spawn().expect("instantiates B");
    let cancel_a = guest_a.canceller();
    let cancel_b = guest_b.canceller();
    let done = Arc::new(AtomicBool::new(false));
    let entered = Arc::new(AtomicBool::new(false));
    std::thread::scope(|scope| {
        let done_w = Arc::clone(&done);
        let entered_w = Arc::clone(&entered);
        scope.spawn(move || {
            entered_w.store(true, Ordering::SeqCst);
            let outcome = guest_a.call("block", b"");
            done_w.store(true, Ordering::SeqCst);
            assert_eq!(outcome.unwrap_err(), WasmError::Cancelled);
        });
        while !entered.load(Ordering::SeqCst) {
            std::hint::spin_loop();
        }
        // Guest B has no in-flight call: these cancels must not
        // disturb A's blocked call.
        let mut hammered = 0u32;
        while !done.load(Ordering::SeqCst) && hammered < 1_000_000 {
            cancel_b.cancel();
            hammered += 1;
        }
        assert_eq!(
            hammered, 1_000_000,
            "B's handle trapped A's in-flight call: cancel is not scoped to its owner"
        );
        assert!(
            !done.load(Ordering::SeqCst),
            "A's call returned while only B's handle fired"
        );
        // A's own handle still traps A: the first bump crosses
        // the one-tick deadline the call armed at entry.
        while !done.load(Ordering::SeqCst) {
            cancel_a.cancel();
        }
    });
}

/// Bounded imports: a 1 MiB log line is truncated into the capped
/// sink — the call succeeds, the sink never exceeds its cap, and no
/// oversize host allocation is built.
#[test]
fn log_flood_stays_bounded() {
    let host = open(&["chatter"], WasmLimits::default());
    let mut guest = host.spawn().expect("instantiates");
    assert_eq!(
        guest.call("chatter", b"").expect("flood succeeds"),
        b"chattered".to_vec()
    );
    let total: usize = guest.log().iter().map(|line| line.len()).sum();
    assert!(
        total <= host.limits().max_log_bytes,
        "sink bounded: {total} <= {}",
        host.limits().max_log_bytes
    );
    assert!(
        guest.log().iter().all(|line| line.len() < (1 << 20)),
        "1 MiB line was truncated, not stored whole"
    );
}

/// Instantiate/dispose churn: 200 spawn/call/drop cycles with
/// `cancel_all` interleaved (no in-flight call, so no-op) stay
/// healthy — per-guest stores reclaim, the host never degrades.
#[test]
fn instantiate_dispose_churn() {
    let host = open(&["echo"], WasmLimits::default());
    for i in 0..200 {
        let mut guest = host.spawn().expect("instantiates");
        assert_eq!(
            guest.call("echo", b"cycle").expect("echo works"),
            b"cycle".to_vec(),
            "cycle {i} healthy"
        );
        drop(guest);
        if i % 10 == 0 {
            host.cancel_all();
        }
    }
    let mut fresh = host.spawn().expect("instantiates after churn");
    assert_eq!(
        fresh.call("echo", b"alive").expect("echo works"),
        b"alive".to_vec()
    );
}

/// The capability table says the host log is a "single `host-log`
/// import, 16 KiB cap, oversize truncated pre-format", and
/// `log_flood_stays_bounded` is the fixture standing behind it. That
/// fixture floods 1 MiB and then asserts `total <= max_log_bytes` — a
/// bound satisfied by *any* cap at or above the entry it happened to
/// write, so the documented 16 KiB was never pinned, and the two
/// behaviours that make the cap a bound rather than a suggestion were
/// untested:
///
/// * the cap is inclusive and actually *reached* — a flood fills it
///   exactly, and once it is full a second flood adds nothing, because
///   the sink's `budget == 0` arm drops the entry instead of storing a
///   prefix;
/// * the cut is on a **character** boundary. The sink truncates the
///   guest's `String`, and the fixture only ever logs ASCII `x`, so
///   `floor_char_boundary` was never exercised. The multi-byte line
///   here comes from the guest's own `"invoke {method}"` log, by
///   granting a method name that contains a two-byte character — no
///   fixture change needed, and the grant check still runs first, so
///   the log only happens because the method really was allowed.
#[test]
fn the_log_sink_is_inclusive_at_its_cap_and_cuts_on_character_boundaries() {
    // The number the table states.
    assert_eq!(
        WasmLimits::default().max_log_bytes,
        1 << 14,
        "docs/design/wasm-substrate-v0.md: a `16 KiB` host-log cap"
    );

    // --- the cap is reached exactly, and then it is full ---------
    let host = open(&["chatter"], WasmLimits::default());
    let cap = host.limits().max_log_bytes;
    let mut guest = host.spawn().expect("instantiates");
    guest.call("chatter", b"").expect("flood succeeds");
    let total: usize = guest.log().iter().map(|line| line.len()).sum();
    assert_eq!(
        total, cap,
        "one flood fills the cap exactly: a cap that is never reached is \
         not asserted by a <= check"
    );
    let before = guest.log().len();
    guest
        .call("chatter", b"")
        .expect("the second flood also succeeds");
    let total: usize = guest.log().iter().map(|line| line.len()).sum();
    assert_eq!(
        total, cap,
        "and a full sink takes no more: the guest cannot grow it past the cap"
    );
    assert_eq!(
        guest.log().len(),
        before,
        "the dropped entry is dropped whole, not stored as an empty line"
    );

    // --- the cut lands on a character boundary ------------------
    // Every `invoke` logs `"invoke {method}"` at level 3, so the stored
    // entry is `"3: "` plus that text.
    let log_after = |cap: usize, method: &str| -> Vec<String> {
        let limits = WasmLimits {
            max_log_bytes: cap,
            ..WasmLimits::default()
        };
        let host = open(&["h\u{e9}llo", "shoout", "shout"], limits);
        let mut guest = host.spawn().expect("instantiates");
        let _ = guest.call(method, b"");
        guest.log().to_vec()
    };
    // The entry is `"3: "` plus the guest's `"invoke {method}"` line, so
    // the text budget is `cap - 3`.
    //
    // `"invoke h\u{e9}llo"` is 13 bytes: 7 for `"invoke "`, one for `h`,
    // two for `\u{e9}`, three for `llo`. With 9 bytes of text room the
    // 9th byte is the *first* byte of `\u{e9}`, and taking it would split
    // the character - so the entry stops at 8 and reads as `"invoke h"`.
    assert_eq!(
        log_after(12, "h\u{e9}llo"),
        ["3: invoke h"],
        "a cut that would split a character stops before it"
    );
    // One byte more of room and the whole character fits.
    assert_eq!(
        log_after(13, "h\u{e9}llo"),
        ["3: invoke h\u{e9}"],
        "a whole character is taken as soon as it fits"
    );
    // The same 13-byte cap and an ASCII name of the same *byte* width
    // (six characters, so both lines are 13 bytes): the cut is identical
    // in bytes and only the character count differs, which is what makes
    // the boundary the rule rather than an accident of counting.
    assert_eq!(
        log_after(13, "shoout"),
        ["3: invoke sho"],
        "an ASCII line of the same width is cut at the same byte"
    );
    // A cap that fits the whole ASCII line stores it whole.
    assert_eq!(
        log_after(15, "shout"),
        ["3: invoke shout"],
        "a whole line is stored when the room is there"
    );
}

/// Cross-call contamination guard for the oom field. The limiter
/// denial recorded in `GuestState::oom` by `memory_growing` (or
/// `table_growing`) is a *this-call* signal: it must be cleared at
/// the top of `WasmGuest::call`, otherwise a guest that bumped the
/// cap on call 1 has the stale `(requested, cap)` poison the
/// classification of call 2 whenever call 2 traps for an unrelated
/// reason. The audit named the bug; the fixture's `trap` method
/// produces the only kind of trap that reaches the oom check
/// (`Trap::Unreachable` — fuel and interrupt are short-circuited
/// before the oom arm is read). The old behavior was that call 2
/// returned `OutOfMemory { requested, cap }` carrying the *stale*
/// values from call 1, so the host's diagnostics lied about the
/// cause of the failure for the rest of the guest's lifetime.
#[test]
fn a_oom_denial_on_one_call_does_not_poison_the_classification_of_the_next_call() {
    let cap: usize = 16 << 20;
    let host = open(
        &["hog", "trap"],
        WasmLimits {
            fuel_per_call: u64::MAX,
            epoch_ticks: u64::MAX,
            max_memory_bytes: cap,
            ..WasmLimits::default()
        },
    );
    let mut guest = host.spawn().expect("instantiates");

    // Call 1: ask for more memory than the cap. The limiter
    // denies, `memory_growing` records `oom = Some((requested, cap))`,
    // and the classifier returns `OutOfMemory` with those values.
    let oversized = (64u64 << 20).to_le_bytes();
    let denied = match guest.call("hog", &oversized) {
        Err(WasmError::OutOfMemory {
            requested,
            cap: got,
        }) => (requested, got),
        other => panic!("oversized hog must be denied as OutOfMemory, got {other:?}"),
    };
    assert_eq!(denied.1, cap, "call 1's reported cap is the host cap");
    assert!(
        denied.0 > cap,
        "call 1's reported request exceeds the cap: {} > {}",
        denied.0,
        cap
    );

    // Call 2: the guest hits `unreachable!()`, the safe trap macro.
    // The host trap is `Trap::Unreachable` (or the
    // component-model equivalent), which the classifier
    // does not recognise as OutOfFuel or Interrupt. Without the
    // oom-clear, the stale `(requested, cap)` from call 1 would
    // match the oom arm and the host would return
    // `OutOfMemory { requested: <call 1's request>, cap }` —
    // a memory message for a guest bug.
    //
    // With the fix, the oom is cleared at the top of `call`, the
    // limiter never sets it (the trap happens before any growth
    // is requested), and the classifier falls through to
    // `WasmError::Trap`.
    match guest.call("trap", b"") {
        Err(WasmError::Trap(_)) => {}
        Err(WasmError::OutOfMemory { .. }) => panic!(
            "call 2's stale oom from call 1 leaked into a non-memory \
             trap; the cross-call contamination the audit named is \
             still present"
        ),
        other => panic!("a real guest trap must surface as Trap, got {other:?}"),
    }
}
