//! Inserts an AES46 `cart` chunk carrying post timers into a WAV file, just before its `data`
//! chunk, and fixes the RIFF size. Any other chunks (`fmt `, `fact`, ...) are kept as they are.
//! `scripts/make-fixtures.sh` uses it to put a cart chunk in an MPEG-in-WAV fixture, the way
//! broadcast systems store MP2 carts.
//!
//! Usage: `cargo run -p aired-media --example add_cart -- <in.wav> <out.wav> <ID=value>...`
//! where ID is a four-character timer id (`SEGs`, `INTe`, `AUDs`, `AUDe`, ...) and the value is
//! in sample frames at the file's own rate. At most eight timers.

use std::path::Path;

/// The fixed part of the cart chunk (through the URL field), and where its timers sit.
const CART_SIZE: usize = 2048;
const POST_TIMER_OFFSET: usize = 684;

fn cart_chunk(timers: &[([u8; 4], u32)]) -> Vec<u8> {
    let mut c = vec![0u8; CART_SIZE];
    c[..4].copy_from_slice(b"0101");
    for (i, (id, value)) in timers.iter().enumerate() {
        let at = POST_TIMER_OFFSET + i * 8;
        c[at..at + 4].copy_from_slice(id);
        c[at + 4..at + 8].copy_from_slice(&value.to_le_bytes());
    }
    let mut chunk = b"cart".to_vec();
    chunk.extend_from_slice(&(CART_SIZE as u32).to_le_bytes());
    chunk.extend_from_slice(&c);
    chunk
}

/// Byte offset of the `data` chunk's header.
fn data_chunk_at(wav: &[u8]) -> usize {
    assert!(wav.len() >= 12 && &wav[..4] == b"RIFF" && &wav[8..12] == b"WAVE", "not a WAV file");
    let mut pos = 12;
    while pos + 8 <= wav.len() {
        if &wav[pos..pos + 4] == b"data" {
            return pos;
        }
        let size = u32::from_le_bytes(wav[pos + 4..pos + 8].try_into().unwrap()) as usize;
        pos += 8 + size + (size & 1);
    }
    panic!("no data chunk");
}

fn main() {
    let args: Vec<String> = std::env::args().collect();
    if args.len() < 4 {
        eprintln!("usage: add_cart <in.wav> <out.wav> <ID=value>...");
        std::process::exit(2);
    }
    let timers: Vec<([u8; 4], u32)> = args[3..]
        .iter()
        .map(|t| {
            let (id, value) = t.split_once('=').expect("a timer is ID=value");
            let id: [u8; 4] = id.as_bytes().try_into().expect("a timer id is four characters");
            (id, value.parse().expect("a timer value is a whole number of frames"))
        })
        .collect();
    assert!(timers.len() <= 8, "a cart chunk holds at most 8 post timers");
    let wav = std::fs::read(Path::new(&args[1])).expect("reading the WAV failed");
    let at = data_chunk_at(&wav);
    let mut out = wav[..at].to_vec();
    out.extend_from_slice(&cart_chunk(&timers));
    out.extend_from_slice(&wav[at..]);
    let riff = u32::try_from(out.len() - 8).expect("file too large for RIFF");
    out[4..8].copy_from_slice(&riff.to_le_bytes());
    std::fs::write(Path::new(&args[2]), out).expect("writing the WAV failed");
}
