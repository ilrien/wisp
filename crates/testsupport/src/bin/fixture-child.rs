//! Test-only line protocol, unrelated to the production plugin protocol.
use std::io::{self, BufRead, Write};

fn main() -> io::Result<()> {
    let input = io::stdin();
    let mut input = input.lock();
    let mut out = io::stdout().lock();
    writeln!(out, "READY")?;
    out.flush()?;
    let mut step = 0;
    loop {
        // No allocation based on untrusted line length.
        let mut command = Vec::new();
        let read = (&mut input).take(32).read_until(b'\n', &mut command)?;
        if read == 0 {
            return Ok(());
        }
        if command.last() != Some(&b'\n') {
            std::process::exit(65);
        }
        let response = match command.as_slice() {
            b"NEXT\n" => {
                let response = match step {
                    0 => "CHUNK a",
                    1 => "CHUNK b",
                    _ => "FINISHED",
                };
                step += usize::from(step < 2);
                response
            }
            b"CANCEL\n" => {
                writeln!(out, "CANCELLED")?;
                out.flush()?;
                return Ok(());
            }
            b"DIE\n" => std::process::exit(23),
            b"EXIT\n" => return Ok(()),
            _ => std::process::exit(64),
        };
        writeln!(out, "{response}")?;
        out.flush()?;
    }
}

use std::io::Read;
