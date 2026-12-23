//! Single-source-of-truth guard: the Rust starter template vendors
//! this crate's `src/lib.rs` as `templates/plugin-rust/src/sdk.rs` so
//! out-of-tree plugins build with zero dependencies. The two files
//! must stay byte-identical; evolve the crate, then copy the file.

use std::path::PathBuf;

#[test]
fn template_sdk_matches_crate_source() {
    let root = PathBuf::from(env!("CARGO_MANIFEST_DIR"));
    let crate_src = std::fs::read_to_string(root.join("src/lib.rs")).expect("crate lib.rs");
    let template_src = std::fs::read_to_string(root.join("../../templates/plugin-rust/src/sdk.rs"))
        .expect("template sdk.rs");
    assert_eq!(
        crate_src, template_src,
        "templates/plugin-rust/src/sdk.rs drifted from crates/pluginsdk/src/lib.rs; \
         copy the crate file over the template file"
    );
}
