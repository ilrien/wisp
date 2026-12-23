//! EVE-41 gate: the WASM host behind public plugin semantics.
//! The guest component is built from source by `build.rs`
//! (workspace member `wasmguestfixture` compiled for
//! `wasm32-unknown-unknown`, then componentized), so `cargo test`
//! alone reproduces the whole pipeline. Temp state only lives in
//! thread scopes; no sleeps, no network, no ambient authority.

use looplib::{ExecutorCtx, ToolExecutor};
use pluginwasm::{WasmError, WasmHost, WasmLimits};
use std::collections::HashSet;

const GUEST: &[u8] = include_bytes!(concat!(env!("OUT_DIR"), "/wisp-guest-fixture.wasm"));

fn grants(methods: &[&str]) -> HashSet<String> {
    methods.iter().map(|m| m.to_string()).collect()
}

fn open(methods: &[&str], limits: WasmLimits) -> WasmHost {
    WasmHost::new(GUEST, limits, grants(methods)).expect("fixture component loads")
}

fn spin_params(count: u64) -> Vec<u8> {
    count.to_le_bytes().to_vec()
}

/// Fixture conformance: granted methods round-trip, the guest logs
/// through the single host import, and invalid bytes fail at load.
#[test]
fn fixture_conformance() {
    let host = open(&["echo", "spin"], WasmLimits::default());
    let mut guest = host.spawn().expect("instantiates");
    assert_eq!(
        guest.call("echo", b"hello-wasm").expect("echo works"),
        b"hello-wasm".to_vec()
    );
    assert_eq!(
        guest.call("spin", &spin_params(1_000)).expect("spin works"),
        b"spun".to_vec()
    );
    assert!(
        guest.log().iter().any(|line| line.contains("invoke echo")),
        "host-log import observed: {:?}",
        guest.log()
    );

    let bad = WasmHost::new(b"not a component", WasmLimits::default(), grants(&["echo"]));
    assert!(
        matches!(bad, Err(WasmError::BadComponent(_))),
        "invalid bytes refused at load: {bad:?}"
    );
}

/// Denied capability: unlisted methods are refused before the guest
/// runs (log sink stays empty); listed-but-unknown methods reach the
/// guest and come back as guest refusals.
#[test]
fn denied_capability() {
    let host = open(&["echo", "nope"], WasmLimits::default());
    let mut guest = host.spawn().expect("instantiates");
    assert_eq!(
        guest.call("admin", b"x").unwrap_err(),
        WasmError::DeniedCapability {
            method: "admin".to_string()
        }
    );
    assert!(
        guest.log().is_empty(),
        "denied call never entered the guest: {:?}",
        guest.log()
    );
    assert!(
        matches!(
            guest.call("nope", b"x").unwrap_err(),
            WasmError::GuestError(detail) if detail.contains("unknown method")
        ),
        "granted-but-unknown is a guest refusal, not a denial"
    );
}

/// Byte limits both ways: oversize params never enter, oversize
/// results never leave.
#[test]
fn byte_limits() {
    let limits = WasmLimits {
        max_param_bytes: 4,
        max_result_bytes: 2,
        ..WasmLimits::default()
    };
    let host = open(&["echo"], limits);
    let mut guest = host.spawn().expect("instantiates");
    assert_eq!(
        guest.call("echo", b"12345").unwrap_err(),
        WasmError::ParamTooLarge { len: 5, max: 4 }
    );
    assert!(guest.log().is_empty(), "oversize params never entered");
    assert_eq!(
        guest.call("echo", b"1234").unwrap_err(),
        WasmError::OutputTooLarge { len: 4, max: 2 }
    );
    // At the boundary both directions pass.
    assert_eq!(
        guest.call("echo", b"12").expect("boundary passes"),
        b"12".to_vec()
    );
}

/// Fuel exhaustion: a huge spin under a tiny budget traps out of the
/// guest into a typed error — never a hang, never silent.
#[test]
fn fuel_exhaustion() {
    let limits = WasmLimits {
        fuel_per_call: 200,
        ..WasmLimits::default()
    };
    let host = open(&["spin"], limits);
    let mut guest = host.spawn().expect("instantiates");
    assert_eq!(
        guest.call("spin", &spin_params(u64::MAX)).unwrap_err(),
        WasmError::FuelExhausted
    );
}

/// Cancellation: a canceller fired from a supervisor scope traps the
/// infinite `block` loop into `Cancelled`. No sleeps and no timing
/// assumption — the worker hammers until the call returns, so every
/// interleaving traps (pre-entry cancels are harmless no-ops; the
/// first cancel after entry fires the one-tick deadline).
#[test]
fn cancellation() {
    // Unbounded fuel: the only trap that can fire is the epoch
    // deadline, so the outcome is deterministically `Cancelled`.
    let limits = WasmLimits {
        fuel_per_call: u64::MAX,
        epoch_ticks: 1,
        ..WasmLimits::default()
    };
    let host = open(&["block"], limits);
    let mut guest = host.spawn().expect("instantiates");
    let canceller = guest.canceller();
    let done = std::sync::Arc::new(std::sync::atomic::AtomicBool::new(false));
    std::thread::scope(|scope| {
        scope.spawn(|| {
            while !done.load(std::sync::atomic::Ordering::SeqCst) {
                canceller.cancel();
            }
        });
        let outcome = guest.call("block", b"");
        done.store(true, std::sync::atomic::Ordering::SeqCst);
        assert_eq!(outcome.unwrap_err(), WasmError::Cancelled);
    });
}

/// Store reclamation: repeated spawn/call/drop cycles stay healthy —
/// fresh fuel, fresh epoch deadline, fresh log sink per guest — and
/// the host survives them all.
#[test]
fn store_reclamation() {
    let host = open(&["echo", "spin"], WasmLimits::default());
    for _ in 0..50 {
        let mut guest = host.spawn().expect("instantiates");
        assert_eq!(
            guest.call("echo", b"cycle").expect("echo works"),
            b"cycle".to_vec()
        );
        drop(guest);
    }
    let mut fresh = host.spawn().expect("instantiates after churn");
    assert_eq!(
        fresh.call("echo", b"still-alive").expect("echo works"),
        b"still-alive".to_vec()
    );
    assert!(
        fresh.log().iter().any(|line| line.contains("invoke echo")),
        "fresh guest has a fresh log sink"
    );
}

/// Public plugin semantics: the guest serves loop dispatch with the
/// grant check as availability and guest reports as failures.
#[test]
fn loop_dispatch_semantics() {
    use looplib::ToolError;
    let host = open(&["echo"], WasmLimits::default());
    let mut guest = host.spawn().expect("instantiates");
    let ctx = ExecutorCtx::for_tests();
    assert_eq!(
        ToolExecutor::execute(&mut guest, &ctx, "echo", b"via-loop"),
        Ok(b"via-loop".to_vec())
    );
    assert_eq!(
        ToolExecutor::execute(&mut guest, &ctx, "admin", b"x"),
        Err(ToolError::Unavailable("wasm method not granted"))
    );
}
