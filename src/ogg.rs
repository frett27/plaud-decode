use std::fs::File;
use std::io::{BufWriter, Write};
use std::path::Path;
use std::sync::OnceLock;

use crate::asr::{AsrAudio, CHANNELS, GRANULE_SAMPLES_PER_FRAME, OPUS_PRESKIP, SAMPLE_RATE_HZ};
use crate::error::Result;

const OGG_SERIAL: u32 = 0x504C_4144; // "PLAD"
const FRAMES_PER_PAGE: usize = 50;

pub fn write_ogg_opus(path: &Path, audio: &AsrAudio) -> Result<()> {
    if let Some(parent) = path.parent() {
        std::fs::create_dir_all(parent)?;
    }
    let file = File::create(path)?;
    let mut writer = BufWriter::new(file);
    write_ogg_opus_to(&mut writer, audio)?;
    writer.flush()?;
    Ok(())
}

pub fn write_ogg_opus_to<W: Write>(writer: &mut W, audio: &AsrAudio) -> Result<()> {
    let head = opus_head();
    let tags = opus_tags();
    write_page(writer, 0, 0, 0x02, &[&head])?;
    write_page(writer, 1, 0, 0x00, &[&tags])?;

    let mut granule = 0u64;
    let frames = &audio.frames;
    if frames.is_empty() {
        write_page(writer, 2, 0, 0x04, &[])?;
        return Ok(());
    }

    for (seq, chunk) in (2u32..).zip(frames.chunks(FRAMES_PER_PAGE)) {
        granule += GRANULE_SAMPLES_PER_FRAME * chunk.len() as u64;
        let last = granule >= GRANULE_SAMPLES_PER_FRAME * frames.len() as u64;
        let packets: Vec<&[u8]> = chunk.iter().map(Vec::as_slice).collect();
        write_page(
            writer,
            seq,
            granule,
            if last { 0x04 } else { 0x00 },
            &packets,
        )?;
    }
    Ok(())
}

fn opus_head() -> Vec<u8> {
    let mut head = b"OpusHead".to_vec();
    head.push(1); // version
    head.push(CHANNELS);
    head.extend_from_slice(&OPUS_PRESKIP.to_le_bytes());
    head.extend_from_slice(&SAMPLE_RATE_HZ.to_le_bytes());
    head.extend_from_slice(&0i16.to_le_bytes()); // output gain
    head.push(0); // channel mapping family
    head
}

fn opus_tags() -> Vec<u8> {
    let vendor = b"plaud-decode";
    let mut tags = b"OpusTags".to_vec();
    tags.extend_from_slice(&(vendor.len() as u32).to_le_bytes());
    tags.extend_from_slice(vendor);
    tags.extend_from_slice(&0u32.to_le_bytes()); // user comment count
    tags
}

fn write_page<W: Write>(
    writer: &mut W,
    seq: u32,
    granule: u64,
    header_type: u8,
    packets: &[&[u8]],
) -> Result<()> {
    let mut lacing = Vec::new();
    for packet in packets {
        let mut remaining = packet.len();
        while remaining >= 255 {
            lacing.push(255);
            remaining -= 255;
        }
        lacing.push(remaining as u8);
    }

    let mut page =
        Vec::with_capacity(27 + lacing.len() + packets.iter().map(|p| p.len()).sum::<usize>());
    page.extend_from_slice(b"OggS");
    page.push(0); // stream structure version
    page.push(header_type);
    page.extend_from_slice(&(granule as i64).to_le_bytes());
    page.extend_from_slice(&OGG_SERIAL.to_le_bytes());
    page.extend_from_slice(&seq.to_le_bytes());
    page.extend_from_slice(&0u32.to_le_bytes()); // CRC placeholder
    page.push(lacing.len() as u8);
    page.extend_from_slice(&lacing);
    for packet in packets {
        page.extend_from_slice(packet);
    }

    let crc = ogg_crc(&page);
    page[22..26].copy_from_slice(&crc.to_le_bytes());
    writer.write_all(&page)?;
    Ok(())
}

fn ogg_crc(data: &[u8]) -> u32 {
    let table = crc_table();
    let mut crc = 0u32;
    for &byte in data {
        let idx = ((crc >> 24) as u8 ^ byte) as usize;
        crc = (crc << 8) ^ table[idx];
    }
    crc
}

fn crc_table() -> &'static [u32; 256] {
    static TABLE: OnceLock<[u32; 256]> = OnceLock::new();
    TABLE.get_or_init(|| {
        let mut table = [0u32; 256];
        for (i, slot) in table.iter_mut().enumerate() {
            let mut crc = (i as u32) << 24;
            for _ in 0..8 {
                crc = if crc & 0x8000_0000 != 0 {
                    (crc << 1) ^ 0x04C1_1DB7
                } else {
                    crc << 1
                };
            }
            *slot = crc;
        }
        table
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::asr::{decode_asr_bytes, FRAME_SIZE};
    use std::io::Cursor;

    #[test]
    fn writes_ogg_magic_and_pages() {
        let mut bytes = vec![0u8; FRAME_SIZE * 3];
        bytes[0] = 0xB8;
        bytes[FRAME_SIZE] = 0xB8;
        bytes[FRAME_SIZE * 2] = 0xB8;
        let audio = decode_asr_bytes(&bytes, Path::new("t.ASR")).unwrap();
        let mut cursor = Cursor::new(Vec::new());
        write_ogg_opus_to(&mut cursor, &audio).unwrap();
        let out = cursor.into_inner();
        assert!(out.starts_with(b"OggS"));
        assert!(out.windows(8).any(|w| w == b"OpusHead"));
        assert!(out.windows(8).any(|w| w == b"OpusTags"));
    }
}
