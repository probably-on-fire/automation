//! Opus packets decoded with libopus (through the `opus` crate, which builds the libopus source
//! that `audiopus_sys` vendors). Symphonia's Ogg reader finds the packets and trims the end of
//! the stream at the last page's granule position; this module reads the identification header
//! (`OpusHead`, RFC 7845 §5.1) and decodes each packet to interleaved `f32` at 48 kHz.
//!
//! Only channel mapping family 0 (mono or stereo, one Opus stream) is played; other families
//! (surround, ambisonics, several streams) are [`MediaError::Unsupported`]. The header's output
//! gain is applied by libopus itself (`OPUS_SET_GAIN`).
//!
//! libopus's float decoder gives the same samples for the same packets every time in one build
//! (it keeps no state but the stream's own); a packet it rejects is dropped, never concealed.

use crate::decode::MediaError;

/// The most samples one Opus packet holds per channel: 120 ms at 48 kHz.
const MAX_PACKET_FRAMES: usize = 5_760;

/// What the `OpusHead` packet says that decoding needs.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) struct OpusHead {
    pub channels: u16,
    /// Samples (at 48 kHz) to drop from the start of the decoded stream.
    pub pre_skip: u16,
    /// Q7.8 dB, applied by the decoder.
    pub output_gain: i16,
}

/// Reads the identification header Symphonia hands over as the track's extra data.
pub(crate) fn parse_head(head: &[u8]) -> Result<OpusHead, MediaError> {
    let bad = |why: &str| MediaError::Decode(format!("Opus header: {why}"));
    if head.len() < 19 || &head[..8] != b"OpusHead" {
        return Err(bad("too short or not an OpusHead packet"));
    }
    // Version: the major part (upper nibble) must be 0.
    if head[8] >> 4 != 0 {
        return Err(MediaError::Unsupported(format!("Opus header version {}", head[8])));
    }
    let channels = u16::from(head[9]);
    let pre_skip = u16::from_le_bytes([head[10], head[11]]);
    let output_gain = i16::from_le_bytes([head[16], head[17]]);
    let mapping_family = head[18];
    if mapping_family != 0 {
        return Err(MediaError::Unsupported(format!(
            "Opus channel mapping family {mapping_family} ({channels} channels): only mono and stereo are played"
        )));
    }
    if !(1..=2).contains(&channels) {
        return Err(bad(&format!("{channels} channels with mapping family 0")));
    }
    Ok(OpusHead { channels, pre_skip, output_gain })
}

/// One Opus stream's decoder.
pub(crate) struct OpusCodec {
    decoder: opus::Decoder,
    channels: usize,
    /// The last packet's samples, interleaved.
    pcm: Vec<f32>,
}

impl OpusCodec {
    pub(crate) fn new(head: &OpusHead) -> Result<OpusCodec, MediaError> {
        let layout = if head.channels == 1 { opus::Channels::Mono } else { opus::Channels::Stereo };
        let mut decoder = opus::Decoder::new(48_000, layout)
            .map_err(|e| MediaError::Decode(format!("Opus decoder: {e}")))?;
        if head.output_gain != 0 {
            decoder
                .set_gain(i32::from(head.output_gain))
                .map_err(|e| MediaError::Decode(format!("Opus output gain: {e}")))?;
        }
        let channels = usize::from(head.channels);
        Ok(OpusCodec { decoder, channels, pcm: vec![0.0; MAX_PACKET_FRAMES * channels] })
    }

    pub(crate) fn channels(&self) -> usize {
        self.channels
    }

    /// Decodes one packet; its samples, interleaved. Err for a packet libopus rejects (or an
    /// empty one, which libopus would conceal as lost): the caller drops it as damaged.
    pub(crate) fn decode(&mut self, packet: &[u8]) -> Result<&[f32], String> {
        if packet.is_empty() {
            return Err("an empty Opus packet".into());
        }
        let frames = self.decoder.decode_float(packet, &mut self.pcm, false).map_err(|e| e.to_string())?;
        Ok(&self.pcm[..frames * self.channels])
    }
}

/// The most pages read looking for the first audio page (the comment header may span a few).
const MAX_HEADER_PAGES: usize = 64;

/// Samples (48 kHz) in one Opus packet, from its TOC byte (RFC 6716 §3.1); `None` when the
/// packet is too short to say.
fn packet_samples(packet: &[u8]) -> Option<u64> {
    let toc = *packet.first()?;
    let config = toc >> 3;
    let frame: u64 = match config {
        0..=11 => [480, 960, 1920, 2880][usize::from(config % 4)],
        12..=15 => [480, 960][usize::from(config % 2)],
        _ => [120, 240, 480, 960][usize::from(config % 4)],
    };
    let frames = match toc & 3 {
        0 => 1,
        1 | 2 => 2,
        _ => u64::from(*packet.get(1)? & 0x3f),
    };
    Some(frame * frames)
}

/// A first audio page whose granule position is less than the samples its packets hold.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) struct ShortFirstPage {
    /// The page's granule position (samples at 48 kHz, the pre-skip included).
    pub granule: u64,
    /// Samples its packets hold less `granule`.
    pub short: u64,
    /// The page ends the stream (its end-of-stream flag is set).
    pub ends_stream: bool,
}

/// For an Ogg Opus stream (`len` bytes): the first audio page, when its granule position falls
/// short of the samples its packets hold. On a page that ends the stream that is end trimming (RFC 7845 §4.5: the granule
/// is the stream's last sample), which is valid; on any other page it would trim the start,
/// which libopusfile refuses. `None` when the stream is not Ogg
/// Opus, the page's granule is not short, or the walk cannot tell (a page or packet cut
/// short, a first audio packet that continues from an earlier page): Symphonia then decides.
/// Seeks and bounded reads only; nothing here allocates more than one page.
pub(crate) fn first_page_short<R: std::io::Read + std::io::Seek>(r: &mut R, len: u64) -> Option<ShortFirstPage> {
    use std::io::SeekFrom;
    let mut at = 0u64;
    let mut serial = None;
    for page_index in 0..MAX_HEADER_PAGES {
        if at.checked_add(27)? > len {
            return None;
        }
        r.seek(SeekFrom::Start(at)).ok()?;
        let mut head = [0u8; 27];
        r.read_exact(&mut head).ok()?;
        if &head[..4] != b"OggS" {
            return None;
        }
        let flags = head[5];
        let granule = u64::from_le_bytes(head[6..14].try_into().ok()?);
        let page_serial = u32::from_le_bytes(head[14..18].try_into().ok()?);
        let mut lacing = vec![0u8; usize::from(head[26])];
        r.read_exact(&mut lacing).ok()?;
        let body_len: u64 = lacing.iter().map(|&l| u64::from(l)).sum();
        let mut body = vec![0u8; usize::try_from(body_len).ok()?];
        r.read_exact(&mut body).ok()?;
        at = at.checked_add(27 + lacing.len() as u64 + body_len)?;
        if page_index == 0 {
            // The identification header, alone on the first page.
            if !body.starts_with(b"OpusHead") {
                return None;
            }
            serial = Some(page_serial);
            continue;
        }
        // Another stream's pages, header pages (granule 0) and pages on which no packet ends.
        if Some(page_serial) != serial || granule == 0 || granule == u64::MAX {
            continue;
        }
        if flags & 0x01 != 0 {
            return None; // The first audio packet began on an earlier page.
        }
        let (mut samples, mut start, mut size) = (0u64, 0usize, 0usize);
        for &l in &lacing {
            size += usize::from(l);
            if l < 255 {
                samples += packet_samples(&body[start..start + size])?;
                start += size;
                size = 0;
            }
        }
        return (granule < samples).then_some(ShortFirstPage {
            granule,
            short: samples - granule,
            ends_stream: flags & 0x04 != 0,
        });
    }
    None
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn packet_sample_counts_follow_the_toc() {
        assert_eq!(packet_samples(&[0b11111_0_00]), Some(960)); // CELT 20 ms, one frame
        assert_eq!(packet_samples(&[0b00011_0_01]), Some(2 * 2880)); // SILK 60 ms, two frames
        assert_eq!(packet_samples(&[0b01101_0_11, 3]), Some(3 * 960)); // hybrid 20 ms, three
        assert_eq!(packet_samples(&[0b10000_0_11]), None); // code 3 without its count byte
        assert_eq!(packet_samples(&[]), None);
    }

    /// The decoder is the libopus that audiopus_sys vendors and builds (see
    /// docs/engine/building.md), never a system copy found some other way. The vendored source
    /// is libopus 1.3.1 but ships without its `package_version` file or git history, so its
    /// CMake build names no version: it reports "libopus unknown". Any packaged libopus (a
    /// distribution's, Homebrew's, vcpkg's) reports its real version, so this tells them apart.
    #[test]
    fn the_vendored_libopus_is_linked() {
        assert_eq!(::opus::version(), "libopus unknown", "a libopus other than the vendored one is linked");
    }

    fn head(channels: u8, pre_skip: u16, gain: i16, family: u8) -> Vec<u8> {
        let mut h = b"OpusHead".to_vec();
        h.extend_from_slice(&[1, channels]);
        h.extend_from_slice(&pre_skip.to_le_bytes());
        h.extend_from_slice(&48_000u32.to_le_bytes());
        h.extend_from_slice(&gain.to_le_bytes());
        h.push(family);
        h
    }

    #[test]
    fn reads_the_identification_header() {
        let h = parse_head(&head(2, 312, -256, 0)).unwrap();
        assert_eq!(h, OpusHead { channels: 2, pre_skip: 312, output_gain: -256 });
        assert_eq!(parse_head(&head(1, 0, 0, 0)).unwrap().channels, 1);
    }

    #[test]
    fn surround_and_odd_headers_are_refused() {
        assert!(matches!(parse_head(&head(6, 312, 0, 1)), Err(MediaError::Unsupported(_))));
        assert!(matches!(parse_head(&head(2, 312, 0, 255)), Err(MediaError::Unsupported(_))));
        assert!(matches!(parse_head(&head(3, 312, 0, 0)), Err(MediaError::Decode(_))));
        assert!(matches!(parse_head(&head(0, 312, 0, 0)), Err(MediaError::Decode(_))));
        assert!(parse_head(&head(2, 312, 0, 0)[..18]).is_err());
        let mut v2 = head(2, 312, 0, 0);
        v2[8] = 0x10;
        assert!(matches!(parse_head(&v2), Err(MediaError::Unsupported(_))));
    }

    #[test]
    fn rejected_and_empty_packets_are_errors_not_panics() {
        let mut c = OpusCodec::new(&OpusHead { channels: 2, pre_skip: 0, output_gain: 0 }).unwrap();
        assert!(c.decode(&[]).is_err());
        // Code 3 (a frame count follows) with no count byte: malformed.
        assert!(c.decode(&[0x03]).is_err());
        // A CELT frame of garbage decodes to 20 ms of something, without panicking.
        let n = c.decode(&[0xFC, 0xFF, 0xFE, 0x00, 0x12]).map(<[f32]>::len);
        assert!(matches!(n, Ok(1_920) | Err(_)), "{n:?}");
    }
}
