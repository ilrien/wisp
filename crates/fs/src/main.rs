//! `wisp-fs` subprocess entry: one absolute root argv, then the
//! production handshake plus `fs/*` dispatch on stdio. Fatal protocol
//! errors exit; call errors are correlated `RpcError` replies and the
//! child stays alive.
use pluginapi::{decode_frame, encode_frame, Frame, PluginProtocol};
use std::io::{BufRead, Read, Write};
use std::path::PathBuf;

const MAX_LINE: u64 = 1_048_576;

fn read_line(input: &mut impl BufRead, what: &str) -> Option<Vec<u8>> {
    let mut line = Vec::new();
    let read = input
        .take(MAX_LINE)
        .read_until(b'\n', &mut line)
        .expect(what);
    if read == 0 {
        return None;
    }
    if line.last() != Some(&b'\n') {
        std::process::exit(64);
    }
    Some(line)
}

fn write_frame(out: &mut impl Write, frame: &Frame) {
    let line = encode_frame(frame).expect("wisp-fs builds valid frames");
    // A closed stdout means the host is gone: there is nobody left
    // to read the frame, and the write fails. Panicking there turned
    // a closed pipe into exit 101 with panic noise on the
    // supervisor's stderr; the plugin SDK's own emitter has been
    // silent on this path since it was fixed.
    let _ = out.write_all(line.as_bytes());
    let _ = out.flush();
}

fn main() {
    let root = std::env::args().nth(1).unwrap_or_else(|| {
        eprintln!("usage: wisp-fs <absolute-root>");
        std::process::exit(2);
    });
    let root = PathBuf::from(&root);
    if !root.is_absolute() {
        eprintln!("wisp-fs root must be absolute");
        std::process::exit(2);
    }
    let root = std::fs::canonicalize(&root).unwrap_or_else(|error| {
        eprintln!("wisp-fs cannot resolve root: {error}");
        std::process::exit(1);
    });
    let input = std::io::stdin();
    let mut input = input.lock();
    let output = std::io::stdout();
    let mut out = output.lock();
    let mut protocol = PluginProtocol::default();
    let line = read_line(&mut input, "wisp-fs reads handshake").expect("handshake line");
    let frame = decode_frame(&line).unwrap_or_else(|_| std::process::exit(64));
    let reply = protocol
        .receive(&frame, &[], |_, _| Ok(Vec::new()))
        .unwrap_or_else(|_| std::process::exit(64))
        .expect("handshake replies");
    write_frame(&mut out, &reply);
    loop {
        let Some(line) = read_line(&mut input, "wisp-fs reads call") else {
            std::process::exit(0);
        };
        let frame = decode_frame(&line).unwrap_or_else(|_| std::process::exit(64));
        let reply = protocol
            .receive(&frame, &fs::METHODS, |method, params| {
                fs::dispatch(&root, method, params)
            })
            .unwrap_or_else(|_| std::process::exit(64));
        if let Some(reply) = reply {
            write_frame(&mut out, &reply);
        }
    }
}
