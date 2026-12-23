//! Minimal Rust component-guest fixture for the WASM host gate.
//!
//! One exported `invoke`: `echo` round-trips bytes, `spin` burns a
//! caller-chosen iteration count (fuel tests), `block` never returns
//! (cancellation tests), `hog` allocates and touches a caller-chosen
//! byte count (memory-limit tests), `chatter` floods the host log
//! with a 1 MiB line (import-bound tests). Anything else is a
//! guest-side refusal — never a hang. The canonical ABI (including
//! the embedded WIT metadata the host componentizes) comes from
//! `wit-bindgen` against `pluginwasm/wit/plugin.wit`.

#![allow(unsafe_code)]

use wit_bindgen::generate;

generate!({
    world: "guest",
    path: "../pluginwasm/wit",
});

struct Fixture;

impl exports::eve::plugin::invocation::Guest for Fixture {
    fn invoke(method: String, params: Vec<u8>) -> Result<Vec<u8>, String> {
        eve::plugin::host_log::log(3, &format!("invoke {method}"));
        match method.as_str() {
            "echo" => Ok(params),
            "spin" => {
                if params.len() != 8 {
                    return Err("spin needs an 8-byte little-endian count".to_string());
                }
                let mut count = [0u8; 8];
                count.copy_from_slice(&params);
                let mut left = u64::from_le_bytes(count);
                while left > 0 {
                    core::hint::spin_loop();
                    left -= 1;
                }
                Ok(b"spun".to_vec())
            }
            "block" => loop {
                core::hint::spin_loop();
            },
            // `Trap::Unreachable` for the host's call-classifier
            // regression. The only way to make call 2 trap with a
            // *non-fuel, non-cancel* reason is a guest-side
            // `unreachable`; `block` traps via fuel/timeout and
            // short-circuits the classifier before the oom check is
            // consulted. Kept here so the cross-call contamination
            // test in `pluginwasm/tests/failures.rs` has a real
            // trap to drive.
            "trap" => unreachable!(),
            "hog" => {
                if params.len() != 8 {
                    return Err("hog needs an 8-byte little-endian count".to_string());
                }
                let mut count = [0u8; 8];
                count.copy_from_slice(&params);
                let n = usize::try_from(u64::from_le_bytes(count))
                    .map_err(|_| "hog count too large".to_string())?;
                // Touch every page so the allocator must really grow
                // linear memory; lazy reservation would dodge the cap.
                let mut owned = Vec::with_capacity(n);
                for i in 0..n {
                    owned.push((i & 0xff) as u8);
                }
                Ok(b"hogged".to_vec())
            }
            "chatter" => {
                eve::plugin::host_log::log(3, &"x".repeat(1 << 20));
                Ok(b"chattered".to_vec())
            }
            _ => Err(format!("unknown method {method}")),
        }
    }
}

export!(Fixture);
