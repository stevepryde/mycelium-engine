//! Audio (`.wav`, `.ogg`, `.mp3`) and font (`.ttf`) validation for `AssetCompiler` (`PROJ-5`).

use crate::assets::{AssetKind, IngestArtifactOutput};

pub(crate) fn ingest_audio(
    rel_path: &str,
    inner_rel: &str,
    bytes: &[u8],
) -> Result<IngestArtifactOutput, String> {
    let ext = rel_path
        .rsplit_once('.')
        .map(|(_, e)| e.to_ascii_lowercase())
        .unwrap_or_default();
    match ext.as_str() {
        "wav" => validate_wav(rel_path, bytes)?,
        "ogg" => validate_ogg(rel_path, bytes)?,
        "mp3" => validate_mp3(rel_path, bytes)?,
        other => return Err(format!("unsupported audio extension `{other}`")),
    }
    Ok(IngestArtifactOutput {
        kind: AssetKind::Audio,
        artifacts: vec![(inner_rel.to_string(), bytes.to_vec())],
        warnings: Vec::new(),
    })
}

pub(crate) fn ingest_font(
    rel_path: &str,
    inner_rel: &str,
    bytes: &[u8],
) -> Result<IngestArtifactOutput, String> {
    let face = ttf_parser::Face::parse(bytes, 0)
        .map_err(|e| format!("invalid TTF font `{rel_path}`: {e}"))?;
    if face.number_of_glyphs() == 0 {
        return Err(format!("TTF font `{rel_path}` has 0 glyphs"));
    }
    if face.units_per_em() == 0 {
        return Err(format!("TTF font `{rel_path}` has invalid 0 units_per_em"));
    }
    Ok(IngestArtifactOutput {
        kind: AssetKind::Font,
        artifacts: vec![(inner_rel.to_string(), bytes.to_vec())],
        warnings: Vec::new(),
    })
}

fn validate_wav(rel_path: &str, bytes: &[u8]) -> Result<(), String> {
    if bytes.len() < 12 || &bytes[0..4] != b"RIFF" || &bytes[8..12] != b"WAVE" {
        return Err(format!("WAV `{rel_path}` missing RIFF/WAVE header"));
    }
    let riff_size = u32::from_le_bytes(bytes[4..8].try_into().unwrap()) as usize;
    if riff_size < 4 || 8usize.saturating_add(riff_size) > bytes.len() {
        return Err(format!("WAV `{rel_path}` RIFF chunk size out of bounds"));
    }

    let mut pos = 12usize;
    let mut found_fmt = false;
    let mut found_data = false;

    while pos + 8 <= bytes.len() {
        let id = &bytes[pos..pos + 4];
        let size = u32::from_le_bytes(bytes[pos + 4..pos + 8].try_into().unwrap()) as usize;
        pos += 8;
        let end = pos
            .checked_add(size)
            .ok_or_else(|| format!("WAV `{rel_path}` chunk size overflow"))?;
        if end > bytes.len() {
            return Err(format!("WAV `{rel_path}` truncated inside chunk"));
        }

        if id == b"fmt " {
            if size < 16 {
                return Err(format!(
                    "WAV `{rel_path}` `fmt ` chunk smaller than 16 bytes"
                ));
            }
            let format_tag = u16::from_le_bytes([bytes[pos], bytes[pos + 1]]);
            let channels = u16::from_le_bytes([bytes[pos + 2], bytes[pos + 3]]);
            let sample_rate = u32::from_le_bytes(bytes[pos + 4..pos + 8].try_into().unwrap());
            let bits_per_sample = u16::from_le_bytes([bytes[pos + 14], bytes[pos + 15]]);
            if !matches!(format_tag, 1 | 3) {
                return Err(format!(
                    "WAV `{rel_path}` unsupported audio format tag {format_tag} (expected PCM/IEEE float)"
                ));
            }
            if !(1..=2).contains(&channels) {
                return Err(format!(
                    "WAV `{rel_path}` unsupported channel count {channels} (expected 1..=2)"
                ));
            }
            if !(8_000..=192_000).contains(&sample_rate) {
                return Err(format!(
                    "WAV `{rel_path}` sample rate {sample_rate} Hz outside 8_000..=192_000 Hz"
                ));
            }
            if !matches!(bits_per_sample, 8 | 16 | 24 | 32) {
                return Err(format!(
                    "WAV `{rel_path}` unsupported bit depth {bits_per_sample}"
                ));
            }
            found_fmt = true;
        } else if id == b"data" {
            if size == 0 {
                return Err(format!("WAV `{rel_path}` has empty `data` chunk"));
            }
            found_data = true;
        }

        pos = end + (size & 1);
    }

    if !found_fmt {
        return Err(format!("WAV `{rel_path}` missing `fmt ` chunk"));
    }
    if !found_data {
        return Err(format!("WAV `{rel_path}` missing `data` chunk"));
    }
    Ok(())
}

fn validate_ogg(rel_path: &str, bytes: &[u8]) -> Result<(), String> {
    if bytes.len() < 27 || &bytes[0..4] != b"OggS" || bytes[4] != 0 {
        return Err(format!("OGG `{rel_path}` missing valid `OggS` page header"));
    }
    let page_segments = bytes[26] as usize;
    let table_end = 27 + page_segments;
    if table_end > bytes.len() {
        return Err(format!("OGG `{rel_path}` truncated inside segment table"));
    }
    let payload_len: usize = bytes[27..table_end].iter().map(|&b| b as usize).sum();
    if table_end + payload_len > bytes.len() {
        return Err(format!(
            "OGG `{rel_path}` truncated inside first page payload"
        ));
    }
    Ok(())
}

fn validate_mp3(rel_path: &str, bytes: &[u8]) -> Result<(), String> {
    let mut offset = 0usize;
    if bytes.len() >= 10 && &bytes[0..3] == b"ID3" {
        let tag_size = ((usize::from(bytes[6] & 0x7F)) << 21)
            | ((usize::from(bytes[7] & 0x7F)) << 14)
            | ((usize::from(bytes[8] & 0x7F)) << 7)
            | usize::from(bytes[9] & 0x7F);
        offset = 10 + tag_size;
        if offset >= bytes.len() {
            return Err(format!("MP3 `{rel_path}` ID3 tag exceeds file length"));
        }
    }
    let frame_slice = &bytes[offset..];
    for w in frame_slice.windows(4) {
        if w[0] == 0xFF && (w[1] & 0xE0) == 0xE0 {
            let version = (w[1] >> 3) & 0x03;
            let layer = (w[1] >> 1) & 0x03;
            let bitrate_idx = (w[2] >> 4) & 0x0F;
            let sample_idx = (w[2] >> 2) & 0x03;
            if version != 1 && layer != 0 && bitrate_idx != 0x0F && sample_idx != 0x03 {
                return Ok(());
            }
        }
    }
    Err(format!(
        "MP3 `{rel_path}` missing valid ID3 / MPEG audio sync frame"
    ))
}
