//! Compile a sorted UTF-8 stress TSV to a new external voice-pack file.
use std::io::{BufReader, Write};

fn main() -> Result<(), Box<dyn std::error::Error>> {
    let args: Vec<_> = std::env::args_os().skip(1).collect();
    let [input, output] = args.as_slice() else {
        return Err("usage: pack_stress sorted.tsv stress.zlex".into());
    };
    let reader = BufReader::new(std::fs::File::open(input)?);
    let bytes = zarya_tts::stress_index::compile(reader)?;
    let mut out = std::fs::OpenOptions::new()
        .write(true)
        .create_new(true)
        .open(output)?;
    out.write_all(&bytes)?;
    out.flush()?;
    Ok(())
}
