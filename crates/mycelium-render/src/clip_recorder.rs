//! Deterministic fixed-`dt` clip artifact encoder: `4×N` contact-sheet `.png`, RIFF `.wav`, and
//! optional `ffmpeg` H.264/AAC `.mp4` (`CAP-6`).

use std::path::{Path, PathBuf};

use image::ImageEncoder;
use image::codecs::png::PngEncoder;
use serde::{Deserialize, Serialize};

use crate::bitmap_font::{draw_text_5x7_clipped, fill_rect_rgba};
use crate::offline_audio::{AudioTelemetry, OfflineAudioBouncer, SAMPLE_RATE_HZ, SilentStretch};

const CONTACT_SHEET_COLS: u32 = 4;
const MAX_KEYFRAMES: usize = 12;

/// Output bundle produced by [`encode_clip_artifacts`] (`CAP-6`).
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct ClipCaptureReport {
    pub frames_captured: usize,
    pub fps: u32,
    pub duration_ticks: u64,
    pub mp4_path: Option<PathBuf>,
    pub wav_path: PathBuf,
    pub contact_sheet_png_path: PathBuf,
    pub audio_telemetry: AudioTelemetry,
    #[serde(default)]
    pub gpu_frame_ms: Option<f32>,
    #[serde(default)]
    pub drawn_triangles: Option<u64>,
}

/// Encode captured `Rgba8` frames and bounced audio into `<clip_id>_sheet.png`, `<clip_id>.wav`,
/// and (when `ffmpeg` is available) `<clip_id>.mp4` (`CAP-6`).
#[allow(clippy::too_many_arguments)]
pub fn encode_clip_artifacts(
    output_dir: &Path,
    clip_id: &str,
    width: u32,
    height: u32,
    fps: u32,
    duration_ticks: u64,
    rgba_frames: &[Vec<u8>],
    bouncer: &OfflineAudioBouncer,
) -> Result<ClipCaptureReport, String> {
    if width == 0 || height == 0 {
        return Err("clip frame dimensions must be non-zero".into());
    }
    if fps == 0 {
        return Err("clip fps must be non-zero".into());
    }
    let expected_frame_bytes = (width as usize) * (height as usize) * 4;
    for (idx, frame) in rgba_frames.iter().enumerate() {
        if frame.len() != expected_frame_bytes {
            return Err(format!(
                "frame {idx} byte length {} does not match {}x{} RGBA8 ({expected_frame_bytes})",
                frame.len(),
                width,
                height
            ));
        }
    }

    std::fs::create_dir_all(output_dir).map_err(|err| {
        format!(
            "failed to create clip output dir {}: {err}",
            output_dir.display()
        )
    })?;

    let safe_id = sanitize_clip_id(clip_id);
    let contact_sheet_png_path = output_dir.join(format!("{safe_id}.png"));
    let wav_path = output_dir.join(format!("{safe_id}.wav"));
    let mp4_candidate = output_dir.join(format!("{safe_id}.mp4"));

    // 1. Build 4xN keyframe contact-sheet PNG sampling up to 12 evenly spaced frames.
    let (sheet_w, sheet_h, sheet_rgba) =
        build_contact_sheet_stamped(width, height, fps, rgba_frames);
    let mut png_bytes = Vec::new();
    PngEncoder::new(&mut png_bytes)
        .write_image(
            &sheet_rgba,
            sheet_w,
            sheet_h,
            image::ExtendedColorType::Rgba8,
        )
        .map_err(|err| format!("failed to encode contact-sheet PNG: {err}"))?;
    std::fs::write(&contact_sheet_png_path, &png_bytes).map_err(|err| {
        format!(
            "failed to write {}: {err}",
            contact_sheet_png_path.display()
        )
    })?;

    // 2. Write 48 kHz PCM16 stereo WAV.
    let wav_bytes = bouncer.encode_wav_pcm16();
    std::fs::write(&wav_path, &wav_bytes)
        .map_err(|err| format!("failed to write {}: {err}", wav_path.display()))?;

    // 3. Finalize AudioTelemetry.
    let audio_telemetry = bouncer.finalize();

    // 4. Encode H.264/AAC MP4 if `ffmpeg` is available on native hosts.
    let mp4_path =
        encode_mp4_if_available(&mp4_candidate, &wav_path, width, height, fps, rgba_frames);

    Ok(ClipCaptureReport {
        frames_captured: rgba_frames.len(),
        fps,
        duration_ticks,
        mp4_path,
        wav_path,
        contact_sheet_png_path,
        audio_telemetry,
        gpu_frame_ms: None,
        drawn_triangles: None,
    })
}

/// Build a `4 x N` contact sheet (`4 * width` by `N * height`) sampling up to 12 evenly spaced frames
/// stamped at a default 30 FPS timebase.
#[must_use]
pub fn build_contact_sheet(
    width: u32,
    height: u32,
    rgba_frames: &[Vec<u8>],
) -> (u32, u32, Vec<u8>) {
    build_contact_sheet_stamped(width, height, 30, rgba_frames)
}

/// Build a `4 x N` contact sheet (`4 * width` by `N * height`) sampling up to 12 evenly spaced frames,
/// stamping each sampled cell with a top-left `f<idx> (<sec>.<ds>s)` badge (`CAP-6`).
#[must_use]
pub fn build_contact_sheet_stamped(
    width: u32,
    height: u32,
    fps: u32,
    rgba_frames: &[Vec<u8>],
) -> (u32, u32, Vec<u8>) {
    let sampled_indices = sample_keyframe_indices(rgba_frames.len(), MAX_KEYFRAMES);
    let rows = sampled_indices
        .len()
        .div_ceil(CONTACT_SHEET_COLS as usize)
        .max(1) as u32;
    let sheet_w = width * CONTACT_SHEET_COLS;
    let sheet_h = height * rows;
    let mut sheet = vec![0_u8; (sheet_w as usize) * (sheet_h as usize) * 4];

    // Dark slate background for unused trailing cells.
    for px in sheet.as_chunks_mut::<4>().0 {
        *px = [14, 16, 22, 255];
    }

    let safe_fps = u64::from(fps.max(1));
    let cell_row_bytes = (width as usize) * 4;
    let sheet_row_bytes = (sheet_w as usize) * 4;
    for (slot, &frame_idx) in sampled_indices.iter().enumerate() {
        let col = (slot as u32) % CONTACT_SHEET_COLS;
        let row = (slot as u32) / CONTACT_SHEET_COLS;
        let src = &rgba_frames[frame_idx];
        let dst_x_bytes = (col as usize) * cell_row_bytes;
        let dst_y_start = (row as usize) * (height as usize);
        for y in 0..(height as usize) {
            let src_start = y * cell_row_bytes;
            let dst_start = (dst_y_start + y) * sheet_row_bytes + dst_x_bytes;
            sheet[dst_start..dst_start + cell_row_bytes]
                .copy_from_slice(&src[src_start..src_start + cell_row_bytes]);
        }

        if width >= 8 && height >= 10 {
            let total_ds = ((frame_idx as u64) * 10 + safe_fps / 2) / safe_fps;
            let sec = total_ds / 10;
            let ds = total_ds % 10;
            let stamp = format!("f{frame_idx} ({sec}.{ds}s)");
            let cell_x0 = (col * width) as i32;
            let cell_y0 = (row * height) as i32;
            let cell_x1 = ((col + 1) * width) as i32;
            let cell_y1 = ((row + 1) * height) as i32;
            let pill_x0 = cell_x0 + 2;
            let pill_y0 = cell_y0 + 2;
            let text_w = (stamp.len() as i32) * 6 - 1;
            let pill_x1 = (pill_x0 + text_w + 4).min(cell_x1 - 1);
            let pill_y1 = (pill_y0 + 9).min(cell_y1 - 1);
            fill_rect_rgba(
                &mut sheet,
                sheet_w,
                sheet_h,
                pill_x0,
                pill_y0,
                pill_x1,
                pill_y1,
                [10, 12, 18, 205],
            );
            draw_text_5x7_clipped(
                &mut sheet,
                sheet_w,
                sheet_h,
                pill_x0 + 2,
                pill_y0 + 1,
                &stamp,
                [245, 248, 255, 255],
                (cell_x0, cell_y0, cell_x1, cell_y1),
            );
        }
    }

    (sheet_w, sheet_h, sheet)
}

fn sample_keyframe_indices(total: usize, max_count: usize) -> Vec<usize> {
    if total == 0 || max_count == 0 {
        return Vec::new();
    }
    if total <= max_count {
        return (0..total).collect();
    }
    if max_count == 1 {
        return vec![0];
    }
    (0..max_count)
        .map(|i| (i * (total - 1)) / (max_count - 1))
        .collect()
}

fn sanitize_clip_id(clip_id: &str) -> String {
    let cleaned: String = clip_id
        .chars()
        .map(|c| {
            if c.is_ascii_alphanumeric() || matches!(c, '_' | '-' | '.') {
                c
            } else {
                '_'
            }
        })
        .collect();
    if cleaned.is_empty() {
        "clip".to_owned()
    } else {
        cleaned
    }
}

#[cfg(target_arch = "wasm32")]
fn encode_mp4_if_available(
    _mp4_path: &Path,
    _wav_path: &Path,
    _width: u32,
    _height: u32,
    _fps: u32,
    _rgba_frames: &[Vec<u8>],
) -> Option<PathBuf> {
    None
}

#[cfg(not(target_arch = "wasm32"))]
fn encode_mp4_if_available(
    mp4_path: &Path,
    wav_path: &Path,
    width: u32,
    height: u32,
    fps: u32,
    rgba_frames: &[Vec<u8>],
) -> Option<PathBuf> {
    if rgba_frames.is_empty() {
        return None;
    }
    let codecs = if cfg!(target_os = "macos") {
        ["h264_videotoolbox", "libx264"]
    } else {
        ["libx264", "h264_videotoolbox"]
    };
    for codec in codecs {
        let _ = std::fs::remove_file(mp4_path);
        if try_ffmpeg_encode(mp4_path, wav_path, width, height, fps, rgba_frames, codec) {
            return Some(mp4_path.to_path_buf());
        }
    }
    let _ = std::fs::remove_file(mp4_path);
    None
}

#[cfg(not(target_arch = "wasm32"))]
fn try_ffmpeg_encode(
    mp4_path: &Path,
    wav_path: &Path,
    width: u32,
    height: u32,
    fps: u32,
    rgba_frames: &[Vec<u8>],
    video_codec: &str,
) -> bool {
    use std::io::Write;
    use std::process::{Command, Stdio};

    let size_arg = format!("{width}x{height}");
    let fps_arg = fps.to_string();
    let mut cmd = Command::new("ffmpeg");
    cmd.args([
        "-y",
        "-loglevel",
        "error",
        "-f",
        "rawvideo",
        "-pix_fmt",
        "rgba",
        "-s",
        &size_arg,
        "-r",
        &fps_arg,
        "-i",
        "-",
        "-i",
    ])
    .arg(wav_path)
    .args([
        "-vf",
        "pad=ceil(iw/2)*2:ceil(ih/2)*2",
        "-c:v",
        video_codec,
        "-pix_fmt",
        "yuv420p",
        "-c:a",
        "aac",
        "-shortest",
    ])
    .arg(mp4_path)
    .stdin(Stdio::piped())
    .stdout(Stdio::null())
    .stderr(Stdio::piped());

    let Ok(mut child) = cmd.spawn() else {
        return false;
    };

    let write_ok = if let Some(mut stdin) = child.stdin.take() {
        std::thread::scope(|scope| {
            let writer = scope.spawn(move || -> bool {
                for frame in rgba_frames {
                    if stdin.write_all(frame).is_err() {
                        return false;
                    }
                }
                stdin.flush().is_ok()
            });
            let status_ok = child.wait().is_ok_and(|s| s.success());
            let wrote_ok = writer.join().unwrap_or(false);
            status_ok && wrote_ok
        })
    } else {
        false
    };

    write_ok && mp4_path.is_file()
}

pub(crate) fn detect_silent_stretches(
    samples: &[f32],
    total_frames: usize,
    sample_rate_hz: u32,
    window_frames: usize,
    threshold: f32,
    min_sec: f32,
) -> Vec<SilentStretch> {
    let mut stretches = Vec::new();
    let mut silent_start_frame: Option<usize> = None;
    for block_start in (0..total_frames).step_by(window_frames) {
        let block_end = (block_start + window_frames).min(total_frames);
        let mut block_peak = 0.0_f32;
        for f in block_start..block_end {
            block_peak = block_peak
                .max(samples[f * 2].abs())
                .max(samples[f * 2 + 1].abs());
        }
        let is_silent = block_peak < threshold;
        match (silent_start_frame, is_silent) {
            (None, true) => silent_start_frame = Some(block_start),
            (Some(start), false) => {
                let dur = ((block_start - start) as f32) / (sample_rate_hz as f32);
                if dur >= min_sec {
                    stretches.push(SilentStretch {
                        start_sec: (start as f32) / (sample_rate_hz as f32),
                        duration_sec: dur,
                    });
                }
                silent_start_frame = None;
            }
            _ => {}
        }
    }
    if let Some(start) = silent_start_frame {
        let dur = ((total_frames - start) as f32) / (sample_rate_hz as f32);
        if dur >= min_sec {
            stretches.push(SilentStretch {
                start_sec: (start as f32) / (sample_rate_hz as f32),
                duration_sec: dur,
            });
        }
    }
    stretches
}

pub(crate) fn decode_wav_mono_f32(bytes: &[u8]) -> Result<Vec<f32>, String> {
    if bytes.len() < 44 || &bytes[0..4] != b"RIFF" || &bytes[8..12] != b"WAVE" {
        return Err("invalid RIFF/WAVE header".into());
    }
    let (mut offset, mut channels, mut sample_rate, mut bits_per_sample, mut format_tag) =
        (12usize, 1_u16, SAMPLE_RATE_HZ, 16_u16, 1_u16);
    let mut data_slice: Option<&[u8]> = None;
    while offset + 8 <= bytes.len() {
        let chunk_id = &bytes[offset..offset + 4];
        let chunk_len =
            u32::from_le_bytes(bytes[offset + 4..offset + 8].try_into().unwrap()) as usize;
        let payload_start = offset + 8;
        let payload_end = payload_start.saturating_add(chunk_len).min(bytes.len());
        if chunk_id == b"fmt " && payload_end - payload_start >= 16 {
            let p = &bytes[payload_start..payload_end];
            format_tag = u16::from_le_bytes([p[0], p[1]]);
            channels = u16::from_le_bytes([p[2], p[3]]).max(1);
            sample_rate = u32::from_le_bytes([p[4], p[5], p[6], p[7]]).max(1);
            bits_per_sample = u16::from_le_bytes([p[14], p[15]]);
        } else if chunk_id == b"data" {
            data_slice = Some(&bytes[payload_start..payload_end]);
            break;
        }
        offset = match payload_start
            .checked_add(chunk_len)
            .and_then(|end| end.checked_add(chunk_len & 1))
        {
            Some(next) => next,
            None => break,
        };
    }
    let data = data_slice.ok_or_else(|| "WAV missing data chunk".to_string())?;
    let bytes_per_sample = match (format_tag, bits_per_sample) {
        (1, 8) => 1usize,
        (1, 16) => 2usize,
        (1, 24) => 3usize,
        (1 | 3, 32) => 4usize,
        _ => {
            return Err(format!(
                "unsupported WAV format tag={format_tag} bits={bits_per_sample}"
            ));
        }
    };
    let ch = usize::from(channels);
    let frame_bytes = ch * bytes_per_sample;
    if frame_bytes == 0 {
        return Err("invalid WAV frame stride".into());
    }
    let mut mono = Vec::with_capacity(data.len() / frame_bytes);
    for frame in data.chunks_exact(frame_bytes) {
        let mut sum = 0.0_f32;
        for c in 0..ch {
            let off = c * bytes_per_sample;
            let sample = match (format_tag, bits_per_sample) {
                (1, 8) => (f32::from(frame[off]) - 128.0) / 128.0,
                (1, 16) => f32::from(i16::from_le_bytes([frame[off], frame[off + 1]])) / 32768.0,
                (1, 24) => {
                    let raw = (i32::from(frame[off])
                        | (i32::from(frame[off + 1]) << 8)
                        | (i32::from(frame[off + 2]) << 16))
                        << 8
                        >> 8;
                    (raw as f32) / 8_388_608.0
                }
                (1, 32) => {
                    let raw = i32::from_le_bytes([
                        frame[off],
                        frame[off + 1],
                        frame[off + 2],
                        frame[off + 3],
                    ]);
                    (f64::from(raw) / 2_147_483_648.0) as f32
                }
                (3, 32) => {
                    let v = f32::from_le_bytes([
                        frame[off],
                        frame[off + 1],
                        frame[off + 2],
                        frame[off + 3],
                    ]);
                    if v.is_finite() { v } else { 0.0 }
                }
                _ => 0.0,
            };
            sum += sample;
        }
        mono.push(sum / (ch as f32));
    }
    if mono.is_empty() {
        return Err("WAV data chunk contains zero audio frames".into());
    }
    if sample_rate == SAMPLE_RATE_HZ {
        return Ok(mono);
    }
    Ok(resample_mono_linear(&mono, sample_rate, SAMPLE_RATE_HZ))
}

fn resample_mono_linear(input: &[f32], src_hz: u32, dst_hz: u32) -> Vec<f32> {
    if input.is_empty() || src_hz == dst_hz || src_hz == 0 || dst_hz == 0 {
        return input.to_vec();
    }
    let out_len = ((input.len() as u64).saturating_mul(u64::from(dst_hz)) / u64::from(src_hz))
        .max(1) as usize;
    let mut out = Vec::with_capacity(out_len);
    let ratio = f64::from(src_hz) / f64::from(dst_hz);
    let last = input.len() - 1;
    for i in 0..out_len {
        let pos = (i as f64) * ratio;
        let idx0 = (pos.floor() as usize).min(last);
        let idx1 = (idx0 + 1).min(last);
        let frac = (pos - (idx0 as f64)) as f32;
        out.push(input[idx0] + (input[idx1] - input[idx0]) * frac);
    }
    out
}

/// Decode WAV (all targets) or MP3/compressed WAV via `rodio` (native targets) into mono 48 kHz `f32` PCM.
pub(crate) fn decode_encoded_audio_mono_48k(bytes: &[u8]) -> Result<Vec<f32>, String> {
    if let Ok(mono) = decode_wav_mono_f32(bytes) {
        return Ok(mono);
    }
    #[cfg(not(target_arch = "wasm32"))]
    {
        use std::io::Cursor;
        use std::num::NonZero;

        use rodio::source::UniformSourceIterator;

        let decoder = rodio::Decoder::new(Cursor::new(bytes.to_vec()))
            .map_err(|err| format!("audio decode failed: {err}"))?;
        let mono_48k: Vec<f32> = UniformSourceIterator::new(
            decoder,
            NonZero::new(1).expect("non-zero channel count"),
            NonZero::new(SAMPLE_RATE_HZ).expect("non-zero sample rate"),
        )
        .collect();
        if mono_48k.is_empty() {
            return Err("decoded audio stream contained 0 samples".into());
        }
        Ok(mono_48k)
    }
    #[cfg(target_arch = "wasm32")]
    {
        decode_wav_mono_f32(bytes)
    }
}
