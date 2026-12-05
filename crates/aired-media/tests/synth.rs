use aired_media::{Shape, tone, write_wav_i16, write_wav_with_cart, write_wav_with_cart_title};

const RATE: u32 = 48_000;

fn shape(fade_out_ms: u32) -> Shape {
    Shape {
        lead_silence_ms: 100,
        body_ms: 500,
        fade_out_ms,
        tail_silence_ms: 100,
        freq_hz: 1000.0,
        level_dbfs: -6.0,
    }
}

#[test]
fn tone_has_requested_shape() {
    let s = tone(RATE, 1, shape(200));
    let lead = 4800;
    let body = 24_000;
    let fade = 9600;
    let tail = 4800;
    assert_eq!(s.len(), lead + body + fade + tail);
    assert!(s[..lead].iter().all(|&x| x == 0.0));
    assert!(s[lead + body + fade..].iter().all(|&x| x == 0.0));

    // Peak of the body is within 0.1 dB of the requested level.
    let peak = s[lead..lead + body].iter().fold(0.0f32, |m, &x| m.max(x.abs()));
    let db = 20.0 * f64::from(peak).log10();
    assert!((db - (-6.0)).abs() < 0.1, "peak {db} dBFS");
    assert!(s.iter().all(|&x| x.abs() <= 1.0));

    // Fade is linear in amplitude and ends at zero: compare with the same signal unfaded.
    let unfaded = tone(RATE, 1, Shape { body_ms: 700, fade_out_ms: 0, ..shape(0) });
    assert_eq!(unfaded.len(), lead + body + fade + tail);
    for i in 0..fade {
        let want = unfaded[lead + body + i] * (1.0 - (i as f32 + 1.0) / fade as f32);
        let got = s[lead + body + i];
        assert!((got - want).abs() < 1e-6, "fade sample {i}: {got} vs {want}");
    }
    assert_eq!(s[lead + body + fade - 1], 0.0);
    // Body is untouched by the fade.
    assert_eq!(&s[..lead + body], &unfaded[..lead + body]);
}

#[test]
fn tone_is_deterministic_and_position_unique() {
    let a = tone(RATE, 2, shape(50));
    let b = tone(RATE, 2, shape(50));
    assert_eq!(a, b);
    // Same value on every channel.
    for f in a.chunks_exact(2) {
        assert_eq!(f[0], f[1]);
    }
    // The marker's period is 1.0007 s, so positions whole seconds apart differ too.
    let long = tone(
        RATE,
        1,
        Shape { lead_silence_ms: 0, body_ms: 61_000, fade_out_ms: 0, tail_silence_ms: 0, ..shape(0) },
    );
    for offset in [RATE as usize / 2, RATE as usize, 2 * RATE as usize, 60 * RATE as usize] {
        assert_ne!(long[100], long[100 + offset], "offset {offset}");
    }
}

#[test]
fn wav_header_is_valid_pcm16() {
    let dir = tempfile::tempdir().unwrap();
    let p = dir.path().join("one.wav");
    write_wav_i16(&p, 48_000, 1, &[0.5]).unwrap();
    let b = std::fs::read(&p).unwrap();
    let mut want: Vec<u8> = Vec::new();
    want.extend_from_slice(b"RIFF");
    want.extend_from_slice(&38u32.to_le_bytes());
    want.extend_from_slice(b"WAVEfmt ");
    want.extend_from_slice(&16u32.to_le_bytes());
    want.extend_from_slice(&1u16.to_le_bytes()); // PCM
    want.extend_from_slice(&1u16.to_le_bytes()); // channels
    want.extend_from_slice(&48_000u32.to_le_bytes());
    want.extend_from_slice(&96_000u32.to_le_bytes()); // byte rate
    want.extend_from_slice(&2u16.to_le_bytes()); // block align
    want.extend_from_slice(&16u16.to_le_bytes());
    want.extend_from_slice(b"data");
    want.extend_from_slice(&2u32.to_le_bytes());
    want.extend_from_slice(&16384i16.to_le_bytes()); // 0.5 * 32767 = 16383.5 rounds to 16384
    assert_eq!(b, want);
}

#[test]
fn wav_clamps_samples() {
    let dir = tempfile::tempdir().unwrap();
    let p = dir.path().join("clamp.wav");
    write_wav_i16(&p, 8000, 1, &[2.0, -2.0, -1.0]).unwrap();
    let b = std::fs::read(&p).unwrap();
    let d = &b[44..];
    assert_eq!(i16::from_le_bytes([d[0], d[1]]), 32767);
    assert_eq!(i16::from_le_bytes([d[2], d[3]]), -32767);
    assert_eq!(i16::from_le_bytes([d[4], d[5]]), -32767);
}

fn find_chunk(b: &[u8], id: &[u8; 4]) -> Option<(usize, usize)> {
    let mut pos = 12;
    while pos + 8 <= b.len() {
        let size = u32::from_le_bytes(b[pos + 4..pos + 8].try_into().unwrap()) as usize;
        if &b[pos..pos + 4] == id {
            return Some((pos + 8, size));
        }
        pos += 8 + size + (size & 1);
    }
    None
}

#[test]
fn cart_chunk_is_at_aes46_offsets() {
    let dir = tempfile::tempdir().unwrap();
    let p = dir.path().join("cart.wav");
    // Odd number of samples in total bytes is impossible for 16-bit; use 3 mono samples.
    write_wav_with_cart(&p, 44_100, 1, &[0.0, 0.25, -0.25], &[(*b"INTs", 1500), (*b"SEGs", 4_000_000_000)])
        .unwrap();
    let b = std::fs::read(&p).unwrap();
    assert_eq!(&b[..4], b"RIFF");
    assert_eq!(u32::from_le_bytes(b[4..8].try_into().unwrap()) as usize, b.len() - 8);
    let (cart, size) = find_chunk(&b, b"cart").expect("cart chunk");
    let (data, dsize) = find_chunk(&b, b"data").expect("data chunk");
    assert!(cart < data, "cart must precede data");
    assert_eq!(dsize, 6);
    assert_eq!(size, 2048);
    assert_eq!(&b[cart..cart + 4], b"0101");
    // Post timers start at offset 684, eight entries of 8 bytes.
    let t = cart + 684;
    assert_eq!(&b[t..t + 4], b"INTs");
    assert_eq!(u32::from_le_bytes(b[t + 4..t + 8].try_into().unwrap()), 1500);
    assert_eq!(&b[t + 8..t + 12], b"SEGs");
    assert_eq!(u32::from_le_bytes(b[t + 12..t + 16].try_into().unwrap()), 4_000_000_000);
    assert!(b[t + 16..t + 64].iter().all(|&x| x == 0), "unused slots zero");
    // Reserved and URL zero-filled.
    assert!(b[cart + 748..cart + 2048].iter().all(|&x| x == 0));
    // Samples intact after the data header.
    assert_eq!(i16::from_le_bytes([b[data + 2], b[data + 3]]), 8192);
}

#[test]
fn cart_rejects_too_many_timers() {
    let dir = tempfile::tempdir().unwrap();
    let p = dir.path().join("x.wav");
    let nine = [(*b"AAAA", 1u32); 9];
    assert!(write_wav_with_cart(&p, 8000, 1, &[0.0], &nine).is_err());
}

/// The Title field (AES46: 64 bytes from offset 4, NUL-padded); a longer title is cut at a
/// character boundary. The rest of the chunk is laid out as without a title.
#[test]
fn cart_title_is_at_its_aes46_offset() {
    let dir = tempfile::tempdir().unwrap();
    let p = dir.path().join("titled.wav");
    write_wav_with_cart_title(&p, 48_000, 2, &[0.0, 0.0], "Morning ID", &[(*b"AUDs", 0), (*b"AUDe", 1)]).unwrap();
    let b = std::fs::read(&p).unwrap();
    let (cart, size) = find_chunk(&b, b"cart").expect("cart chunk");
    assert_eq!(size, 2048);
    assert_eq!(&b[cart + 4..cart + 14], b"Morning ID");
    assert!(b[cart + 14..cart + 68].iter().all(|&x| x == 0));
    assert_eq!(&b[cart + 68..cart + 684], &[0u8; 616][..], "artist to user-defined fields stay empty");
    assert_eq!(&b[cart + 684..cart + 688], b"AUDs");

    // 63 ASCII bytes and a two-byte character: the character does not fit, and is left out.
    let long = format!("{}é and more", "a".repeat(63));
    write_wav_with_cart_title(&p, 48_000, 2, &[0.0, 0.0], &long, &[]).unwrap();
    let b = std::fs::read(&p).unwrap();
    let (cart, _) = find_chunk(&b, b"cart").unwrap();
    assert_eq!(&b[cart + 4..cart + 67], "a".repeat(63).as_bytes());
    assert_eq!(b[cart + 67], 0);
}
