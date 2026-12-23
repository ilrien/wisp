//! Records the committed eval corpus.
//!
//! `cargo run -p eval --example record_corpus -- <out-dir>`
//! writes one `*.eval` image per canonical script. The committed
//! images under `crates/eval/fixtures/` are the regression
//! baseline: the corpus gate replays them and requires an exact
//! sequence match, so re-recording is a deliberate baseline change,
//! never a refresh.

use eval::{record, ScriptEvent};

fn corpus() -> Vec<(&'static str, &'static str, &'static str, Vec<ScriptEvent>)> {
    use ScriptEvent::*;
    vec![
        (
            "openai-gpt-x",
            "scripted-openai",
            "gpt-x",
            vec![
                Text(b"working on it".to_vec()),
                ToolCall {
                    id: "call-1".to_string(),
                    name: "echo".to_string(),
                    args: b"{}".to_vec(),
                },
                TurnEnd,
                Text(b"done".to_vec()),
                RunEnd,
            ],
        ),
        (
            "local-tiny-y",
            "scripted-local",
            "tiny-y",
            vec![
                ToolCall {
                    id: "call-1".to_string(),
                    name: "echo".to_string(),
                    args: b"{}".to_vec(),
                },
                TurnEnd,
                ToolCall {
                    id: "call-2".to_string(),
                    name: "echo".to_string(),
                    args: b"{}".to_vec(),
                },
                TurnEnd,
                Text(b"both settled".to_vec()),
                RunEnd,
            ],
        ),
        (
            "openai-denial",
            "scripted-openai",
            "gpt-x",
            vec![
                ToolCall {
                    id: "call-1".to_string(),
                    name: "nope".to_string(),
                    args: b"{}".to_vec(),
                },
                RunEnd,
            ],
        ),
        (
            "openai-multicall",
            "scripted-openai",
            "gpt-x",
            vec![
                Text(b"two calls, one turn".to_vec()),
                ToolCall {
                    id: "call-1".to_string(),
                    name: "echo".to_string(),
                    args: b"{}".to_vec(),
                },
                ToolCall {
                    id: "call-2".to_string(),
                    name: "echo".to_string(),
                    args: b"{}".to_vec(),
                },
                TurnEnd,
                Text(b"both done".to_vec()),
                RunEnd,
            ],
        ),
        // Per-provider labels ride the same scripted loop: replay is
        // provider-blind (the script drives `ScriptedProvider`, never a
        // wire adapter), so these pin the loop baseline under each
        // provider's name rather than wire behavior — wire parsing per
        // shape is pinned by the provider matrix tests instead.
        // DeepSeek and Grok/xAI need no fixtures of their own: both
        // ride `ApiShape::OpenAi`, so the openai fixtures already cover
        // their loop-visible behavior.
        (
            "anthropic-claude-x",
            "scripted-anthropic",
            "claude-x",
            vec![
                Text(b"working anthropic turn".to_vec()),
                ToolCall {
                    id: "call-1".to_string(),
                    name: "echo".to_string(),
                    args: b"{}".to_vec(),
                },
                TurnEnd,
                Text(b"anthropic done".to_vec()),
                RunEnd,
            ],
        ),
        (
            "gemini-flash-x",
            "scripted-gemini",
            "flash-x",
            vec![
                Text(b"two gemini calls, one turn".to_vec()),
                ToolCall {
                    id: "call-1".to_string(),
                    name: "echo".to_string(),
                    args: b"{}".to_vec(),
                },
                ToolCall {
                    id: "call-2".to_string(),
                    name: "echo".to_string(),
                    args: b"{}".to_vec(),
                },
                TurnEnd,
                Text(b"gemini both done".to_vec()),
                RunEnd,
            ],
        ),
    ]
}

fn main() {
    let out = std::env::args()
        .nth(1)
        .expect("usage: record_corpus <out-dir>");
    let out = std::path::PathBuf::from(out);
    std::fs::create_dir_all(&out).expect("out dir writable");
    let scratch = out.join("scratch-record");
    let _ = std::fs::remove_dir_all(&scratch);
    let tools = vec!["echo".to_string()];
    for (name, provider, model, script) in corpus() {
        let fixture = record(&scratch.join(name), provider, model, &tools, &script)
            .expect("recorded fixture");
        let path = out.join(format!("{name}.eval"));
        fixture.save(&path).expect("saved fixture");
        println!(
            "{name}.eval: {}/{} ({} script steps, {} expect events)",
            fixture.provider,
            fixture.model,
            fixture.script.len(),
            fixture.expect.len()
        );
    }
    std::fs::remove_dir_all(&scratch).expect("scratch removed");
}
