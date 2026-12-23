//! EVE-50 gate: both planned scenarios run against thresholds
//! declared before either run. Reports record measurements,
//! accepted/rejected work, and state preservation. A threshold
//! breach fails here; the fix must change the system, never the
//! declared numbers.

use soak::scenario::{run_scenario, Scenario};

/// Serial gate: both scenarios share one test-process tree, so the
/// quiescent idle-CPU window of one must never overlap the load
/// phase of the other (the tree genuinely would not be idle).
static SOAK_SERIAL: std::sync::Mutex<()> = std::sync::Mutex::new(());

#[test]
fn single_plugin_baseline_meets_declared_thresholds() {
    let _guard = SOAK_SERIAL.lock().expect("soak serial");
    let report = run_scenario(Scenario::BASELINE);
    println!("{}", report.render());
    assert!(report.accepted >= 200, "sustained load accepted");
    assert!(report.saturation_rejections > 0, "quota stopped work");
    assert!(report.state_survived, "acknowledged state byte-exact");
    assert!(report.snapshot_failed_safely, "oversize snapshot skips");
    assert!(report.passed(), "baseline meets every threshold");
}

#[test]
fn multi_plugin_slow_observer_meets_declared_thresholds() {
    let _guard = SOAK_SERIAL.lock().expect("soak serial");
    let report = run_scenario(Scenario::MULTI_SLOW);
    println!("{}", report.render());
    assert!(report.accepted >= 300, "sustained load accepted");
    assert!(report.saturation_rejections > 0, "quota stopped work");
    assert!(report.state_survived, "acknowledged state byte-exact");
    assert!(report.observer_converged, "lagging observer resyncs");
    assert!(report.passed(), "multi-plugin run meets every threshold");
}

/// A soak that ran nothing is a FAIL, not a PASS.
///
/// The binary's loop is `while Instant::now() < deadline`, so a
/// requested duration of 0 — a truncated script, a typo'd variable, a
/// clock jump — never enters it, and the unconditional tail printed
/// `SOAK PASS iters=0` and exited 0. `docs/release/soak-8h-pass.md`
/// treats a green tail as the gate evidence, so that "evidence" could
/// describe a run that evaluated no threshold at all.
#[test]
fn a_zero_iteration_run_is_a_failure() {
    let output = std::process::Command::new(env!("CARGO_BIN_EXE_soak"))
        .arg("0")
        .output()
        .expect("the soak binary runs");
    let text = format!(
        "{}{}",
        String::from_utf8_lossy(&output.stdout),
        String::from_utf8_lossy(&output.stderr)
    );
    assert!(
        !output.status.success(),
        "a run with no iteration must exit non-zero: {text}"
    );
    assert!(
        !text.contains("SOAK PASS"),
        "and must not print a pass: {text}"
    );
    assert!(
        text.contains("no scenario ran"),
        "it names the reason: {text}"
    );
}
