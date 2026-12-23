#![warn(clippy::unwrap_used)]
pub fn deliberate_lint(value: Option<u32>) -> u32 {
    value.unwrap()
}
