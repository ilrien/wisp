//! `wisp-conformance`: run a caller-composed check suite
//! against a local plugin binary.
//!
//! ```text
//! wisp-conformance [--protocol] [--lifecycle] [--stubborn]
//!   [--tool METHOD --params JSON (--expect-ok TEXT | --expect-err CODE:SUBSTR)]...
//!   [--cancel METHOD --params JSON --code N]
//!   [--provider POLLS:TERMINAL]...
//!   [--output-limit METHOD --params JSON]
//!   [--handshake-ms N] [--call-ms N] [--grace-ms N]
//!   -- <binary> [args...]
//! ```
//!
//! Exit 0: all checks pass. Exit 1: checks failed. Exit 2:
//! runner error (bad flags, relative binary).
use std::path::PathBuf;
use std::time::Duration;

use conformance::{
    CancelCase, PluginTarget, ProviderCase, RunnerConfig, Suite, ToolCase, ToolExpect,
};

fn usage() -> ! {
    eprintln!("usage: wisp-conformance [check flags] -- <binary> [args...]");
    eprintln!("  --protocol --lifecycle --stubborn");
    eprintln!("  --tool METHOD --params JSON (--expect-ok TEXT | --expect-err CODE:SUBSTR)");
    eprintln!("  --cancel METHOD --params JSON --code N");
    eprintln!("  --provider POLLS:TERMINAL");
    eprintln!("  --output-limit METHOD --params JSON");
    eprintln!("  --handshake-ms N --call-ms N --grace-ms N");
    std::process::exit(2);
}

fn flag_value(args: &[String], pos: &mut usize, flag: &str) -> String {
    *pos += 1;
    if *pos >= args.len() {
        eprintln!("{flag} takes a value");
        usage();
    }
    args[*pos].clone()
}

fn main() {
    let args: Vec<String> = std::env::args().skip(1).collect();
    let mut suite = Suite::new(RunnerConfig::default());
    let mut config = RunnerConfig::default();
    let mut pos = 0;
    let mut pending_tool: Option<(String, String)> = None;
    let mut pending_cancel: Option<(String, String)> = None;
    let mut pending_limit: Option<(String, String)> = None;
    let mut binary: Option<String> = None;
    let mut extra: Vec<String> = Vec::new();
    while pos < args.len() {
        let arg = args[pos].clone();
        match arg.as_str() {
            "--" => {
                if pos + 1 >= args.len() {
                    eprintln!("-- takes a binary path");
                    usage();
                }
                binary = Some(args[pos + 1].clone());
                extra = args[pos + 2..].to_vec();
                break;
            }
            "--protocol" => suite = suite.protocol(),
            "--lifecycle" => suite = suite.lifecycle(),
            "--stubborn" => suite = suite.stubborn(),
            "--tool" => {
                let method = flag_value(&args, &mut pos, "--tool");
                pending_tool = Some((method, String::new()));
            }
            "--params" => {
                let params = flag_value(&args, &mut pos, "--params");
                if let Some((method, _)) = pending_tool.take() {
                    pending_tool = Some((method, params));
                } else if let Some((method, _)) = pending_cancel.take() {
                    pending_cancel = Some((method, params));
                } else if let Some((method, _)) = pending_limit.take() {
                    pending_limit = Some((method, params));
                } else {
                    eprintln!("--params without --tool/--cancel/--output-limit");
                    usage();
                }
            }
            "--expect-ok" => {
                let text = flag_value(&args, &mut pos, "--expect-ok");
                match pending_tool.take() {
                    Some((method, params)) if !params.is_empty() => {
                        suite = suite.tools(vec![ToolCase {
                            method,
                            params_json: params,
                            expect: ToolExpect::OkEquals(text.into_bytes()),
                        }]);
                    }
                    _ => {
                        eprintln!("--expect-ok needs --tool METHOD --params JSON first");
                        usage();
                    }
                }
            }
            "--expect-err" => {
                let spec = flag_value(&args, &mut pos, "--expect-err");
                let (code, fragment) = spec.split_once(':').unwrap_or_else(|| {
                    eprintln!("--expect-err takes CODE:SUBSTR");
                    usage();
                });
                let code: i32 = code.parse().unwrap_or_else(|_| {
                    eprintln!("--expect-err code must be i32");
                    usage();
                });
                match pending_tool.take() {
                    Some((method, params)) if !params.is_empty() => {
                        suite = suite.tools(vec![ToolCase {
                            method,
                            params_json: params,
                            expect: ToolExpect::ErrCode {
                                code,
                                message_contains: fragment.to_string(),
                            },
                        }]);
                    }
                    _ => {
                        eprintln!("--expect-err needs --tool METHOD --params JSON first");
                        usage();
                    }
                }
            }
            "--cancel" => {
                let method = flag_value(&args, &mut pos, "--cancel");
                pending_cancel = Some((method, String::new()));
            }
            "--code" => {
                let code = flag_value(&args, &mut pos, "--code");
                let code: i32 = code.parse().unwrap_or_else(|_| {
                    eprintln!("--code must be i32");
                    usage();
                });
                match pending_cancel.take() {
                    Some((method, params)) if !params.is_empty() => {
                        suite = suite.cancel(CancelCase {
                            method,
                            params_json: params,
                            expect_code: code,
                        });
                    }
                    _ => {
                        eprintln!("--code needs --cancel METHOD --params JSON first");
                        usage();
                    }
                }
            }
            "--provider" => {
                let spec = flag_value(&args, &mut pos, "--provider");
                let (polls, terminal) = spec.split_once(':').unwrap_or_else(|| {
                    eprintln!("--provider takes POLLS:TERMINAL");
                    usage();
                });
                let polls: u32 = polls.parse().unwrap_or_else(|_| {
                    eprintln!("--provider polls must be u32");
                    usage();
                });
                suite = suite.providers(vec![ProviderCase {
                    polls,
                    terminal_event: terminal.to_string(),
                }]);
            }
            "--output-limit" => {
                let method = flag_value(&args, &mut pos, "--output-limit");
                pending_limit = Some((method, String::new()));
            }
            "--handshake-ms" => {
                let ms = flag_value(&args, &mut pos, "--handshake-ms");
                config.handshake_deadline =
                    Duration::from_millis(ms.parse().unwrap_or_else(|_| {
                        eprintln!("--handshake-ms must be u64");
                        usage();
                    }));
            }
            "--call-ms" => {
                let ms = flag_value(&args, &mut pos, "--call-ms");
                config.call_deadline = Duration::from_millis(ms.parse().unwrap_or_else(|_| {
                    eprintln!("--call-ms must be u64");
                    usage();
                }));
            }
            "--grace-ms" => {
                let ms = flag_value(&args, &mut pos, "--grace-ms");
                config.shutdown_grace = Duration::from_millis(ms.parse().unwrap_or_else(|_| {
                    eprintln!("--grace-ms must be u64");
                    usage();
                }));
            }
            other => {
                eprintln!("unknown flag {other:?}");
                usage();
            }
        }
        pos += 1;
    }
    // Late --params completing a pending case at end of flags.
    if let Some((method, params)) = pending_limit.take() {
        if params.is_empty() {
            eprintln!("--output-limit needs --params JSON");
            usage();
        }
        suite = suite.output_limit(&method, &params);
    } else if pending_tool.is_some() || pending_cancel.is_some() {
        eprintln!("dangling --tool/--cancel without expectation");
        usage();
    }
    let Some(binary) = binary else {
        eprintln!("missing -- <binary>");
        usage();
    };
    // Deadlines may have been set after checks were added;
    // checks read config at run time, so apply last.
    suite.set_config(config);
    let target = PluginTarget::new(PathBuf::from(binary), extra);
    let report = suite.run(&target);
    print!("{}", report.render(&target));
    if report.runner_error.is_some() {
        std::process::exit(2);
    }
    if report.ok() {
        std::process::exit(0);
    }
    std::process::exit(1);
}
