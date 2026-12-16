use std::collections::{HashMap, VecDeque};
use std::io::{BufRead, BufReader, Cursor, Read, Write};
use std::path::Path;
use std::sync::mpsc::{self, Receiver, RecvTimeoutError};
use std::time::{Duration, Instant};

use cpal::traits::StreamTrait;
use hound::{SampleFormat as WavSampleFormat, WavSpec, WavWriter};
use rustpotter::{WakewordRef, WakewordRefBuildFromBuffers, WakewordSave};

use crate::audio::open_mono_capture_stream;
use crate::config::ANTIGRAVITY_MODEL_FILE;

const SAMPLES_PER_PHRASE: usize = 5;
const MFCC_SIZE: u16 = 16;

const FRAME_MS: usize = 20;
const PRE_ROLL_MS: usize = 200;
const TRIM_LEAD_PAD_MS: usize = 120;
const TRIM_TRAIL_PAD_MS: usize = 140;
const TRAILING_SILENCE_STOP_MS: usize = 400;
const MAX_SPEECH_MS: usize = 2500;
const MIN_UTTERANCE_MS: usize = 450;
const MAX_UTTERANCE_MS: usize = 2500;
const MIN_PEAK_AMPLITUDE: f32 = 0.015;
const ONSET_TIMEOUT_SECS: u64 = 8;

pub fn models_exist(dir: &Path) -> bool {
    dir.join(ANTIGRAVITY_MODEL_FILE).is_file()
}

pub fn run_enrollment(dir: &Path) -> Result<(), String> {
    let mut console = EnrollmentConsole::open()?;

    let _ = writeln!(
        console.out,
        "=============================================================="
    );
    let _ = writeln!(
        console.out,
        " AntigravityCaller - Offline Wake-Word Voice Enrollment"
    );
    let _ = writeln!(
        console.out,
        "=============================================================="
    );
    let _ = writeln!(
        console.out,
        "This wizard builds your local wake-word reference (.rpw) in:"
    );
    let _ = writeln!(console.out, "  {}", dir.display());
    let _ = writeln!(
        console.out,
        "You will speak \"Hey Antigravity\" 5 times clearly in a quiet room."
    );
    let _ = writeln!(console.out);

    let (audio_tx, audio_rx) = mpsc::sync_channel::<Vec<f32>>(64);
    let (stream, sample_rate) = open_mono_capture_stream(audio_tx)?;
    stream
        .play()
        .map_err(|e| format!("Failed to start microphone capture stream: {e}"))?;

    let _ = writeln!(
        console.out,
        "Microphone stream active at {} Hz (mono-converted).",
        sample_rate
    );
    let _ = writeln!(
        console.out,
        "Measuring ambient room noise for ~0.5s — please stay quiet..."
    );
    let _ = console.out.flush();

    let noise_floor = measure_noise_floor(&audio_rx, sample_rate);
    let _ = writeln!(
        console.out,
        "Ambient noise floor calibrated (RMS: {:.4}).\n",
        noise_floor
    );

    let (model_key, display_phrase, file_name) =
        ("hey_antigravity", "Hey Antigravity", ANTIGRAVITY_MODEL_FILE);

    let mut sample_buffers: HashMap<String, Vec<u8>> = HashMap::with_capacity(SAMPLES_PER_PHRASE);

    let _ = writeln!(
        console.out,
        "--------------------------------------------------------------"
    );
    let _ = writeln!(
        console.out,
        "Phrase: \"{display_phrase}\" ({SAMPLES_PER_PHRASE} samples)"
    );
    let _ = write!(
        console.out,
        "Press ENTER when ready to begin recording \"{display_phrase}\"..."
    );
    let _ = console.out.flush();
    wait_for_enter(&mut console.inp);

    // Discard keyboard-click audio immediately after Enter
    std::thread::sleep(Duration::from_millis(180));
    drain_audio(&audio_rx);

    let mut idx = 1usize;
    while idx <= SAMPLES_PER_PHRASE {
        let _ = writeln!(
            console.out,
            "  [{idx}/{SAMPLES_PER_PHRASE}] Listening... Speak \"{display_phrase}\" clearly now."
        );
        let _ = console.out.flush();

        match capture_single_utterance(&audio_rx, sample_rate, noise_floor) {
            Ok(trimmed) => {
                let duration_ms = (trimmed.len() as u64 * 1000) / sample_rate as u64;
                let wav_bytes = encode_wav_bytes(&trimmed, sample_rate)?;
                sample_buffers.insert(format!("sample_{idx}.wav"), wav_bytes);
                beep_async(660, 45);
                let _ = writeln!(
                    console.out,
                    "  [{idx}/{SAMPLES_PER_PHRASE}] Captured ({duration_ms} ms)."
                );
                idx += 1;
                std::thread::sleep(Duration::from_millis(450));
                drain_audio(&audio_rx);
            }
            Err(reason) => {
                let _ = writeln!(
                    console.out,
                    "  [{idx}/{SAMPLES_PER_PHRASE}] {reason} Please try sample {idx} again."
                );
                std::thread::sleep(Duration::from_millis(250));
                drain_audio(&audio_rx);
            }
        }
    }

    let _ = writeln!(console.out, "Building {file_name}...");
    let wakeword = WakewordRef::new_from_sample_buffers(
        model_key.to_string(),
        None,
        None,
        sample_buffers,
        MFCC_SIZE,
    )?;
    let rpw_bytes = wakeword.save_to_buffer()?;
    save_atomic(&dir.join(file_name), &rpw_bytes)?;
    let _ = writeln!(
        console.out,
        "Saved {} successfully.\n",
        dir.join(file_name).display()
    );

    drop(stream);
    beep_async(880, 90);
    let _ = writeln!(
        console.out,
        "=============================================================="
    );
    let _ = writeln!(
        console.out,
        " Voice enrollment complete! \"Hey Antigravity\" model is ready."
    );
    let _ = writeln!(
        console.out,
        "=============================================================="
    );
    let _ = console.out.flush();
    std::thread::sleep(Duration::from_millis(1200));

    Ok(())
}

fn save_atomic(target: &Path, bytes: &[u8]) -> Result<(), String> {
    let file_name = target
        .file_name()
        .and_then(|n| n.to_str())
        .unwrap_or("wakeword.rpw");
    let tmp_path = target.with_file_name(format!("{file_name}.tmp"));
    std::fs::write(&tmp_path, bytes)
        .map_err(|e| format!("Failed writing {}: {e}", tmp_path.display()))?;
    if target.exists() {
        let _ = std::fs::remove_file(target);
    }
    std::fs::rename(&tmp_path, target)
        .map_err(|e| format!("Failed renaming {} to {}: {e}", tmp_path.display(), target.display()))?;
    Ok(())
}

fn drain_audio(rx: &Receiver<Vec<f32>>) {
    while rx.try_recv().is_ok() {}
}

fn wait_for_enter(inp: &mut BufReader<Box<dyn Read>>) {
    let mut line = String::new();
    let _ = inp.read_line(&mut line);
}

fn measure_noise_floor(rx: &Receiver<Vec<f32>>, sample_rate: u32) -> f32 {
    let frame_len = ((sample_rate as usize * FRAME_MS) / 1000).max(1);
    let mut pending = Vec::new();
    let mut rms_values = Vec::new();
    let start = Instant::now();

    while start.elapsed() < Duration::from_millis(500) {
        match rx.recv_timeout(Duration::from_millis(50)) {
            Ok(chunk) => {
                pending.extend_from_slice(&chunk);
                while pending.len() >= frame_len {
                    let frame: Vec<f32> = pending.drain(0..frame_len).collect();
                    rms_values.push(frame_rms(&frame));
                }
            }
            Err(RecvTimeoutError::Timeout) => {}
            Err(RecvTimeoutError::Disconnected) => break,
        }
    }

    if rms_values.is_empty() {
        return 0.002;
    }
    rms_values.sort_by(f32::total_cmp);
    rms_values[rms_values.len() / 2].clamp(0.0005, 0.04)
}

fn capture_single_utterance(
    rx: &Receiver<Vec<f32>>,
    sample_rate: u32,
    noise_floor: f32,
) -> Result<Vec<f32>, String> {
    let frame_len = ((sample_rate as usize * FRAME_MS) / 1000).max(1);
    let pre_roll_frames = (PRE_ROLL_MS / FRAME_MS).max(1);
    let stop_silence_frames = (TRAILING_SILENCE_STOP_MS / FRAME_MS).max(1);
    let max_speech_frames = (MAX_SPEECH_MS / FRAME_MS).max(10);

    let onset_thresh = (noise_floor * 3.0).max(0.008);
    let sustain_thresh = (noise_floor * 2.2).max(0.006);

    let mut pending = Vec::new();
    let mut pre_roll: VecDeque<Vec<f32>> = VecDeque::with_capacity(pre_roll_frames + 1);
    let mut captured: Vec<f32> = Vec::new();

    let mut speech_started = false;
    let mut onset_streak = 0usize;
    let mut silence_frames = 0usize;
    let mut speech_frames = 0usize;

    let deadline = Instant::now() + Duration::from_secs(ONSET_TIMEOUT_SECS);

    loop {
        if !speech_started && Instant::now() >= deadline {
            return Err("Timed out waiting for speech.".to_string());
        }

        let chunk = match rx.recv_timeout(Duration::from_millis(50)) {
            Ok(c) => c,
            Err(RecvTimeoutError::Timeout) => continue,
            Err(RecvTimeoutError::Disconnected) => {
                return Err("Audio input stream disconnected.".to_string());
            }
        };

        pending.extend_from_slice(&chunk);
        while pending.len() >= frame_len {
            let frame: Vec<f32> = pending.drain(0..frame_len).collect();
            let rms = frame_rms(&frame);

            if !speech_started {
                if pre_roll.len() >= pre_roll_frames {
                    pre_roll.pop_front();
                }
                pre_roll.push_back(frame);

                if rms >= onset_thresh {
                    onset_streak += 1;
                    if onset_streak >= 3 {
                        speech_started = true;
                        for f in pre_roll.drain(..) {
                            captured.extend_from_slice(&f);
                            speech_frames += 1;
                        }
                    }
                } else {
                    onset_streak = 0;
                }
            } else {
                captured.extend_from_slice(&frame);
                speech_frames += 1;

                if rms < sustain_thresh {
                    silence_frames += 1;
                } else {
                    silence_frames = 0;
                }

                if silence_frames >= stop_silence_frames || speech_frames >= max_speech_frames {
                    return trim_utterance(&captured, sample_rate, noise_floor)
                        .ok_or_else(|| "Recording was too short or too quiet.".to_string());
                }
            }
        }
    }
}

pub fn frame_rms(samples: &[f32]) -> f32 {
    if samples.is_empty() {
        return 0.0;
    }
    let sum_sq: f32 = samples.iter().map(|&s| s * s).sum();
    (sum_sq / samples.len() as f32).sqrt()
}

/// Trims leading and trailing silence while retaining tight onset/offset padding
/// so `rustpotter`'s MFCC extractor and median RMS reference are accurate.
pub fn trim_utterance(samples: &[f32], sample_rate: u32, noise_floor: f32) -> Option<Vec<f32>> {
    if samples.is_empty() || sample_rate == 0 {
        return None;
    }

    let frame_len = ((sample_rate as usize * FRAME_MS) / 1000).max(1);
    let frames: Vec<&[f32]> = samples.chunks(frame_len).collect();
    if frames.is_empty() {
        return None;
    }

    let peak = samples
        .iter()
        .fold(0.0f32, |acc, &s| acc.max(s.abs()));
    if peak < MIN_PEAK_AMPLITUDE {
        return None;
    }

    let threshold = (noise_floor * 2.4).max(0.005).max(peak * 0.025);

    let mut first_active = None;
    let mut last_active = 0usize;
    for (idx, frame) in frames.iter().enumerate() {
        if frame_rms(frame) >= threshold {
            if first_active.is_none() {
                first_active = Some(idx);
            }
            last_active = idx;
        }
    }

    let first_idx = first_active?;
    let lead_pad_frames = (TRIM_LEAD_PAD_MS / FRAME_MS).max(1);
    let trail_pad_frames = (TRIM_TRAIL_PAD_MS / FRAME_MS).max(1);

    let start_frame = first_idx.saturating_sub(lead_pad_frames);
    let end_frame = (last_active + 1 + trail_pad_frames).min(frames.len());

    let start_sample = start_frame * frame_len;
    let end_sample = (end_frame * frame_len).min(samples.len());
    if end_sample <= start_sample {
        return None;
    }

    let trimmed = samples[start_sample..end_sample].to_vec();
    let min_samples = (sample_rate as usize * MIN_UTTERANCE_MS) / 1000;
    let max_samples = (sample_rate as usize * MAX_UTTERANCE_MS) / 1000;

    if trimmed.len() < min_samples {
        return None;
    }
    if trimmed.len() > max_samples {
        return Some(trimmed[..max_samples].to_vec());
    }

    Some(trimmed)
}

pub fn encode_wav_bytes(samples: &[f32], sample_rate: u32) -> Result<Vec<u8>, String> {
    let spec = WavSpec {
        channels: 1,
        sample_rate,
        bits_per_sample: 32,
        sample_format: WavSampleFormat::Float,
    };
    let mut cursor = Cursor::new(Vec::new());
    {
        let mut writer =
            WavWriter::new(&mut cursor, spec).map_err(|e| format!("WavWriter error: {e}"))?;
        for &sample in samples {
            writer
                .write_sample(sample)
                .map_err(|e| format!("WavWriter write error: {e}"))?;
        }
        writer
            .finalize()
            .map_err(|e| format!("WavWriter finalize error: {e}"))?;
    }
    Ok(cursor.into_inner())
}

fn beep_async(freq_hz: u32, duration_ms: u32) {
    #[cfg(windows)]
    {
        std::thread::spawn(move || unsafe {
            let _ = windows::Win32::System::Diagnostics::Debug::Beep(freq_hz, duration_ms);
        });
    }
    #[cfg(not(windows))]
    {
        let _ = (freq_hz, duration_ms);
    }
}

struct EnrollmentConsole {
    out: Box<dyn Write>,
    inp: BufReader<Box<dyn Read>>,
    #[cfg(windows)]
    allocated_console: bool,
}

impl EnrollmentConsole {
    fn open() -> Result<Self, String> {
        #[cfg(windows)]
        {
            use std::fs::OpenOptions;
            use std::os::windows::io::AsRawHandle;
            use windows::core::w;
            use windows::Win32::Foundation::HANDLE;
            use windows::Win32::System::Console::{
                AllocConsole, SetConsoleTitleW, SetStdHandle, STD_ERROR_HANDLE, STD_INPUT_HANDLE,
                STD_OUTPUT_HANDLE,
            };

            let allocated_console = unsafe { AllocConsole().is_ok() };
            unsafe {
                let _ = SetConsoleTitleW(w!("AntigravityCaller - Wake-Word Voice Enrollment"));
            }

            let con_out = OpenOptions::new()
                .read(true)
                .write(true)
                .open("CONOUT$")
                .map_err(|e| format!("Failed to open CONOUT$: {e}"))?;
            let con_in = OpenOptions::new()
                .read(true)
                .write(true)
                .open("CONIN$")
                .map_err(|e| format!("Failed to open CONIN$: {e}"))?;

            unsafe {
                let out_h = HANDLE(con_out.as_raw_handle() as _);
                let in_h = HANDLE(con_in.as_raw_handle() as _);
                let _ = SetStdHandle(STD_OUTPUT_HANDLE, out_h);
                let _ = SetStdHandle(STD_ERROR_HANDLE, out_h);
                let _ = SetStdHandle(STD_INPUT_HANDLE, in_h);
            }

            Ok(Self {
                out: Box::new(con_out),
                inp: BufReader::new(Box::new(con_in)),
                allocated_console,
            })
        }

        #[cfg(not(windows))]
        {
            Ok(Self {
                out: Box::new(std::io::stdout()),
                inp: BufReader::new(Box::new(std::io::stdin())),
            })
        }
    }
}

impl Drop for EnrollmentConsole {
    fn drop(&mut self) {
        let _ = self.out.flush();
        #[cfg(windows)]
        if self.allocated_console {
            unsafe {
                let _ = windows::Win32::System::Console::FreeConsole();
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::audio::build_rustpotter_detector;
    use crate::config::AppConfig;

    fn synthesize_phrase(sample_rate: u32, duration_ms: usize, base_hz: f32, sweep_hz: f32) -> Vec<f32> {
        let total = (sample_rate as usize * duration_ms) / 1000;
        let mut out = Vec::with_capacity(total);
        let mut phase1 = 0.0f32;
        let mut phase2 = 0.0f32;
        for i in 0..total {
            let t = i as f32 / total as f32;
            let env = (std::f32::consts::PI * t).sin()
                * (0.65 + 0.35 * (2.0 * std::f32::consts::PI * 3.5 * t).sin().abs());
            let f = base_hz + sweep_hz * t;
            phase1 += 2.0 * std::f32::consts::PI * f / sample_rate as f32;
            phase2 += 2.0 * std::f32::consts::PI * (f * 2.3) / sample_rate as f32;
            let s = 0.35 * env * (0.7 * phase1.sin() + 0.3 * phase2.sin());
            out.push(s);
        }
        out
    }

    #[test]
    fn trim_utterance_strips_silence_and_keeps_padding() {
        let sr = 16_000u32;
        let mut audio = vec![0.0f32; 16_000]; // 1s leading silence
        let phrase = synthesize_phrase(sr, 700, 180.0, 220.0);
        audio.extend_from_slice(&phrase);
        audio.extend(vec![0.0f32; 16_000]); // 1s trailing silence

        let trimmed = trim_utterance(&audio, sr, 0.001).expect("expected trimmed phrase");
        // Expect ~700ms + ~180ms padding (~880ms = ~14080 samples), strictly much shorter than 2.7s
        assert!(trimmed.len() >= 11_200 && trimmed.len() <= 16_000);
    }

    #[test]
    fn trim_utterance_rejects_silence_and_too_short_clicks() {
        let sr = 16_000u32;
        assert!(trim_utterance(&vec![0.0f32; 16_000], sr, 0.001).is_none());
        let short_click = synthesize_phrase(sr, 120, 220.0, 40.0);
        assert!(trim_utterance(&short_click, sr, 0.001).is_none());
    }

    #[test]
    fn builds_saves_loads_and_detects_dual_rpw_models() {
        let sr = 16_000u32;
        let tmp = std::env::temp_dir().join(format!("dva_enroll_test_{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&tmp);
        std::fs::create_dir_all(&tmp).unwrap();

        let mut ag_samples = HashMap::new();
        for i in 0..5 {
            let audio = synthesize_phrase(sr, 760 + i * 10, 170.0 + i as f32 * 4.0, 260.0);
            ag_samples.insert(format!("ag_{i}.wav"), encode_wav_bytes(&audio, sr).unwrap());
        }
        let ag_ref = WakewordRef::new_from_sample_buffers(
            "hey_antigravity".to_string(),
            None,
            None,
            ag_samples,
            MFCC_SIZE,
        )
        .unwrap();
        assert!(ag_ref.threshold.is_none());
        save_atomic(&tmp.join(ANTIGRAVITY_MODEL_FILE), &ag_ref.save_to_buffer().unwrap()).unwrap();

        assert!(models_exist(&tmp));

        let cfg = AppConfig::default();
        let mut detector = build_rustpotter_detector(&cfg, sr, &tmp).unwrap();
        let frame_len = detector.get_samples_per_frame();

        let mut stream_samples = vec![0.0f32; 8_000];
        stream_samples.extend_from_slice(&synthesize_phrase(sr, 780, 178.0, 260.0));
        stream_samples.extend(vec![0.0f32; 16_000]);

        let mut detected: Option<String> = None;
        for chunk in stream_samples.chunks_exact(frame_len) {
            if let Some(d) = detector.process_samples(chunk.to_vec()) {
                detected = Some(d.name);
                break;
            }
        }
        assert_eq!(detected.as_deref(), Some("hey_antigravity"));

        let _ = std::fs::remove_dir_all(&tmp);
    }

    #[test]
    fn detects_repeated_utterances_across_speed_and_volume_variations() {
        let sr = 16_000u32;
        let tmp = std::env::temp_dir().join(format!("dva_repeat_test_{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&tmp);
        std::fs::create_dir_all(&tmp).unwrap();

        let mut ag_samples = HashMap::new();
        for i in 0..5 {
            let audio = synthesize_phrase(sr, 760 + i * 10, 170.0 + i as f32 * 4.0, 260.0);
            ag_samples.insert(format!("ag_{i}.wav"), encode_wav_bytes(&audio, sr).unwrap());
        }
        let ag_ref = WakewordRef::new_from_sample_buffers(
            "hey_antigravity".to_string(),
            None,
            None,
            ag_samples,
            MFCC_SIZE,
        )
        .unwrap();
        save_atomic(&tmp.join(ANTIGRAVITY_MODEL_FILE), &ag_ref.save_to_buffer().unwrap()).unwrap();

        let cfg = AppConfig::default();
        assert_eq!(cfg.min_scores, 8);
        assert!((cfg.threshold - 0.5).abs() < 1e-6);

        let mut detector = build_rustpotter_detector(&cfg, sr, &tmp).unwrap();
        let frame_len = detector.get_samples_per_frame();

        let run_phrase = |det: &mut rustpotter::Rustpotter, dur_ms: usize, base: f32, sweep: f32| {
            let mut buf = vec![0.0f32; 8_000];
            let quiet: Vec<f32> = synthesize_phrase(sr, dur_ms, base, sweep)
                .into_iter()
                .map(|s| s * 0.25)
                .collect();
            buf.extend_from_slice(&quiet);
            buf.extend(vec![0.0f32; 16_000]);
            for chunk in buf.chunks_exact(frame_len) {
                if let Some(d) = det.process_samples(chunk.to_vec()) {
                    det.reset();
                    return Some(d.name);
                }
            }
            None
        };

        // ~15% faster & 0.25x amplitude
        assert_eq!(
            run_phrase(&mut detector, 660, 178.0, 260.0).as_deref(),
            Some("hey_antigravity")
        );
        // ~15% slower & 0.25x amplitude on repeated invocation
        assert_eq!(
            run_phrase(&mut detector, 895, 178.0, 260.0).as_deref(),
            Some("hey_antigravity")
        );

        let _ = std::fs::remove_dir_all(&tmp);
    }

    #[test]
    fn real_world_noisy_and_pitch_shifted_detection_and_random_sound_rejection() {
        let sr = 48_000u32;
        let synth = |dur_ms: usize, f0: f32, f1: f32, noise: f32, seed: u64| -> Vec<f32> {
            let n = (sr as usize * dur_ms) / 1000;
            let mut out = Vec::with_capacity(n);
            let mut p1 = 0.0f32;
            let mut p2 = 0.0f32;
            let mut rng = seed;
            for i in 0..n {
                let t = i as f32 / n as f32;
                let env = (std::f32::consts::PI * t).sin()
                    * (0.6 + 0.4 * (2.0 * std::f32::consts::PI * 4.0 * t).sin().abs());
                let f = f0 + (f1 - f0) * t;
                p1 += 2.0 * std::f32::consts::PI * f / sr as f32;
                p2 += 2.0 * std::f32::consts::PI * (f * 2.2) / sr as f32;
                rng = rng.wrapping_mul(6364136223846793005).wrapping_add(1);
                let r = (((rng >> 33) as f32) / (u32::MAX as f32 / 2.0)) - 1.0;
                out.push(0.25 * env * (0.7 * p1.sin() + 0.3 * p2.sin()) + noise * r);
            }
            out
        };

        let tmp = std::env::temp_dir().join(format!("dva_real_world_test_{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&tmp);
        std::fs::create_dir_all(&tmp).unwrap();

        let mut ag_samples = HashMap::new();
        for i in 0..5 {
            let mut s = vec![0.003f32; (sr as usize * 120) / 1000];
            s.extend(synth(
                880 + i * 20,
                165.0 + i as f32 * 4.0,
                310.0 + i as f32 * 4.0,
                0.004,
                i as u64 + 1,
            ));
            s.extend(vec![0.003f32; (sr as usize * 140) / 1000]);
            ag_samples.insert(format!("ag_{i}.wav"), encode_wav_bytes(&s, sr).unwrap());
        }
        let ag_ref = WakewordRef::new_from_sample_buffers(
            "hey_antigravity".into(),
            None,
            None,
            ag_samples,
            MFCC_SIZE,
        )
        .unwrap();
        save_atomic(&tmp.join(ANTIGRAVITY_MODEL_FILE), &ag_ref.save_to_buffer().unwrap()).unwrap();

        let cfg = AppConfig::default();
        let mut detector = build_rustpotter_detector(&cfg, sr, &tmp).unwrap();
        let fl = detector.get_samples_per_frame();

        // 1. Positive: +8% pitch shift, +10% slower, 2.5x noise, 0.35x quieter
        let mut positive = vec![0.002f32; sr as usize / 2];
        let varied: Vec<f32> = synth(960, 178.0, 335.0, 0.010, 999)
            .into_iter()
            .map(|x| x * 0.35)
            .collect();
        positive.extend(varied);
        positive.extend(vec![0.002f32; sr as usize]);

        let mut det = None;
        for ch in positive.chunks_exact(fl) {
            if let Some(d) = detector.process_samples(ch.to_vec()) {
                det = Some(d.name);
                break;
            }
        }
        assert_eq!(det.as_deref(), Some("hey_antigravity"));

        // 2. Random broadband noise bursts & impulse clicks must NOT trigger
        detector.reset();
        let mut random_sounds = Vec::with_capacity(sr as usize * 4);
        let mut rng = 0xDEAD_BEEFu64;
        for i in 0..(sr as usize * 4) {
            rng = rng.wrapping_mul(6364136223846793005).wrapping_add(1);
            let r = (((rng >> 33) as f32) / (u32::MAX as f32 / 2.0)) - 1.0;
            let click = if i % 19_000 < 400 { 0.45 * r } else { 0.02 * r };
            random_sounds.push(click);
        }
        for ch in random_sounds.chunks_exact(fl) {
            assert!(
                detector.process_samples(ch.to_vec()).is_none(),
                "random sound unexpectedly triggered"
            );
        }

        // 3. Unrelated speech contour must NOT trigger
        detector.reset();
        let mut unrelated = vec![0.002f32; sr as usize / 2];
        unrelated.extend(synth(750, 520.0, 740.0, 0.008, 777));
        unrelated.extend(vec![0.002f32; sr as usize]);
        for ch in unrelated.chunks_exact(fl) {
            assert!(
                detector.process_samples(ch.to_vec()).is_none(),
                "unrelated speech unexpectedly triggered"
            );
        }

        let _ = std::fs::remove_dir_all(&tmp);
    }
}
