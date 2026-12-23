use tuilib::styles::{parse_overlay_with_errors, Roles};
fn main() {
    let path = std::env::args()
        .nth(1)
        .unwrap_or_else(|| "/home/dev/.config/wisp/styles.toml".to_string());
    let text = std::fs::read_to_string(&path).unwrap_or_else(|e| panic!("read {path}: {e}"));
    let (overlay, errors) = parse_overlay_with_errors(&text);
    println!("file:   {path}");
    println!("errors: {errors:?}");
    println!("bytes:  {}", text.len());
    let roles = Roles::defaults().merged_with_overlay(overlay);
    println!("user.bold        = {:?}", roles.user.bold);
    println!("user.fg          = {:?}", roles.user.fg);
    println!("system.italic    = {:?}", roles.system.italic);
    println!("system.fg        = {:?}", roles.system.fg);
    println!("assistant.fg     = {:?}", roles.assistant.fg);
    println!("status_strip.fg  = {:?}", roles.status_strip.fg);
    println!("error.fg         = {:?}", roles.error.fg);
    println!("banner.fg        = {:?}", roles.banner.fg);
    println!("banner.bg        = {:?}", roles.banner.bg);
    println!("tool_running.fg  = {:?}", roles.tool_running.fg);
}
