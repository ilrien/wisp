//! Test-only subprocess child for the fixture-frontend
//! cancellation leg: speaks the production handshake, then parks
//! (never a sleep) until the supervisor kills it. Mirrors the
//! `hang-call` mode of the supervise fixture through the public
//! plugin protocol only.
use pluginapi::{decode_frame, encode_frame, PluginProtocol};
use std::io::{BufRead, Write};

fn main() {
    let input = std::io::stdin();
    let mut input = input.lock();
    let output = std::io::stdout();
    let mut out = output.lock();
    let mut line = Vec::new();
    input
        .read_until(b'\n', &mut line)
        .expect("child reads handshake");
    let frame = decode_frame(&line).expect("handshake decodes");
    let mut protocol = PluginProtocol::default();
    let reply = protocol
        .receive(&frame, &[], |_, _| Ok(Vec::new()))
        .expect("handshake accepted")
        .expect("handshake replies");
    let bytes = encode_frame(&reply).expect("reply encodes");
    out.write_all(bytes.as_bytes()).expect("child replies");
    out.flush().expect("child flushes");
    std::thread::park();
}
