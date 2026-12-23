//! Wall-clock soak loop (EVE-71 beta exit): alternates the two
//! declared soak scenarios until `<seconds>` elapse. Every iteration
//! must pass its declared thresholds; the first breach exits
//! nonzero immediately — soak signal is never averaged away.
//! Usage: `soak <seconds>`.

use std::time::{Duration, Instant};

use soak::scenario::{run_scenario, Scenario};

fn stamp() -> String {
    // Wall-clock stamp per iter/report line: epoch seconds make
    // multi-run log forensics possible without extra deps.
    std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map(|d| d.as_secs().to_string())
        .unwrap_or_else(|_| "?".to_string())
}

fn main() {
    let secs: u64 = std::env::args()
        .nth(1)
        .expect("usage: soak <seconds>")
        .parse()
        .expect("seconds is a non-negative integer");
    let deadline = Instant::now() + Duration::from_secs(secs);
    let scenarios = [Scenario::BASELINE, Scenario::MULTI_SLOW];
    let mut iters: u64 = 0;
    let mut accepted: u64 = 0;
    while Instant::now() < deadline {
        let scenario = scenarios[(iters % scenarios.len() as u64) as usize];
        let report = run_scenario(scenario);
        iters += 1;
        accepted += report.accepted;
        println!(
            "[{}] --- soak iter {iters} scenario={} ---",
            stamp(),
            scenario.name
        );
        println!("{}", report.render());
        if !report.passed() {
            println!(
                "[{}] SOAK FAIL iter={iters} scenario={}",
                stamp(),
                scenario.name
            );
            std::process::exit(1);
        }
    }
    // A run that executed no scenario is not a pass.
    //
    // `while Instant::now() < deadline` never enters the loop when the
    // requested duration is 0 (or a clock jump outran a short one), and
    // the unconditional PASS below then exited 0 with every threshold
    // verdict skipped. `docs/release/soak-8h-pass.md` treats a green
    // tail as the gate evidence, so a truncated or typo'd invocation
    // could produce "evidence" for a soak that never ran.
    if iters == 0 {
        println!(
            "[{}] SOAK FAIL iters=0 — no scenario ran, so no threshold was evaluated",
            stamp()
        );
        std::process::exit(1);
    }
    println!("[{}] SOAK PASS iters={iters} accepted={accepted}", stamp());
}
