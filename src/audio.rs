use std::collections::VecDeque;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::mpsc::{self, Receiver, RecvTimeoutError, SyncSender, TrySendError};
use std::sync::Arc;
use std::thread::{self, JoinHandle};
use std::time::{Duration, Instant};

use cpal::traits::{DeviceTrait, HostTrait, StreamTrait};
use cpal::{
    BufferSize, ErrorKind, FromSample, Sample, SampleFormat as CpalSampleFormat, SizedSample,
    StreamConfig, SupportedStreamConfig,
};
use rustpotter::{Rustpotter, RustpotterConfig, SampleFormat as RpSampleFormat, ScoreMode};

use crate::config::{AppConfig, ANTIGRAVITY_MODEL_FILE};

pub const TARGET_SAMPLE_RATE: u32 = 16_000;
const DETECTOR_SCORE_REF: f32 = 0.232;
const DETECTOR_AVG_THRESHOLD: f32 = 0.36;
const DETECTOR_BAND_SIZE: u16 = 7;
const PRE_ROLL_FRAMES: usize = 24; // ~720ms at 30ms/frame
const SPEECH_HOLD_MS: u64 = 2400;
const RECENT_ACTIVITY_WINDOW: usize = 50; // ~1.5s at 30ms/frame
const MIN_ACTIVE_SPEECH_FRAMES: usize = 7; // ~210ms active speech required
const MIN_SPEECH_PEAK_RMS: f32 = 0.007;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum TriggerKind {
    Antigravity,
}

#[derive(Debug, Clone, Copy)]
#[cfg_attr(not(windows), allow(dead_code))]
pub enum AudioCommand {
    SetPaused(bool),
    SuspendForEnroll,
    ResumeFromEnroll,
    Reload,
    Shutdown,
}

pub struct AudioEngineHandle {
    cmd_tx: mpsc::Sender<AudioCommand>,
    join_handle: Option<JoinHandle<()>>,
}

impl AudioEngineHandle {
    #[cfg_attr(not(windows), allow(dead_code))]
    pub fn send(&self, cmd: AudioCommand) {
        let _ = self.cmd_tx.send(cmd);
    }

    pub fn shutdown(&mut self) {
        let _ = self.cmd_tx.send(AudioCommand::Shutdown);
        if let Some(handle) = self.join_handle.take() {
            let _ = handle.join();
        }
    }
}

impl Drop for AudioEngineHandle {
    fn drop(&mut self) {
        self.shutdown();
    }
}

pub fn spawn_audio_engine(
    app_dir: PathBuf,
    initial_config: AppConfig,
    trigger_tx: mpsc::Sender<TriggerKind>,
) -> AudioEngineHandle {
    let (cmd_tx, cmd_rx) = mpsc::channel::<AudioCommand>();
    let join_handle = thread::Builder::new()
        .name("agc-detector".to_string())
        .spawn(move || {
            detector_loop(app_dir, initial_config, cmd_rx, trigger_tx);
        })
        .expect("failed to spawn detector thread");

    AudioEngineHandle {
        cmd_tx,
        join_handle: Some(join_handle),
    }
}

struct ActiveCapture {
    stream: cpal::Stream,
    audio_rx: Receiver<Vec<f32>>,
    detector: Rustpotter,
    errored: Arc<AtomicBool>,
}

fn try_start_capture(
    app_dir: &Path,
    config: &AppConfig,
    prefer_default_only: bool,
) -> Result<ActiveCapture, String> {
    let (audio_tx, audio_rx) = mpsc::sync_channel::<Vec<f32>>(128);
    let errored = Arc::new(AtomicBool::new(false));
    let (stream, actual_sample_rate, info) =
        open_mono_capture_stream_inner(audio_tx, errored.clone(), prefer_default_only)?;
    let detector = build_rustpotter_detector(config, actual_sample_rate, app_dir)?;
    stream
        .play()
        .map_err(|e| format!("Failed to start audio stream: {e}"))?;

    crate::log::event(&format!(
        "audio capture started: {info} (threshold={:.2}, min_scores={}, score_ref={DETECTOR_SCORE_REF:.2}, band={DETECTOR_BAND_SIZE})",
        config.threshold, config.min_scores
    ));

    Ok(ActiveCapture {
        stream,
        audio_rx,
        detector,
        errored,
    })
}

fn detector_loop(
    app_dir: PathBuf,
    mut config: AppConfig,
    cmd_rx: Receiver<AudioCommand>,
    trigger_tx: mpsc::Sender<TriggerKind>,
) {
    let mut paused = false;
    let mut suspended_for_enroll = false;
    let mut last_trigger: Option<Instant> = None;
    let mut logged_open_err = false;
    let mut prefer_default_only = false;
    let mut capture = match try_start_capture(&app_dir, &config, prefer_default_only) {
        Ok(active) => Some(active),
        Err(err) => {
            crate::log::event(&format!("initial audio capture failed: {err}"));
            logged_open_err = true;
            None
        }
    };

    loop {
        if paused || suspended_for_enroll {
            match cmd_rx.recv() {
                Ok(cmd) => {
                    if handle_command(
                        cmd,
                        &app_dir,
                        &mut config,
                        &mut paused,
                        &mut suspended_for_enroll,
                        &mut prefer_default_only,
                        &mut capture,
                    ) {
                        break;
                    }
                }
                Err(_) => break,
            }
            continue;
        }

        if capture.is_none() {
            match try_start_capture(&app_dir, &config, prefer_default_only) {
                Ok(active) => {
                    logged_open_err = false;
                    capture = Some(active);
                }
                Err(err) => {
                    if !logged_open_err {
                        crate::log::event(&format!("audio capture retry pending: {err}"));
                        logged_open_err = true;
                    }
                    match cmd_rx.recv_timeout(Duration::from_secs(3)) {
                        Ok(cmd) => {
                            if handle_command(
                                cmd,
                                &app_dir,
                                &mut config,
                                &mut paused,
                                &mut suspended_for_enroll,
                                &mut prefer_default_only,
                                &mut capture,
                            ) {
                                break;
                            }
                        }
                        Err(RecvTimeoutError::Timeout) => {}
                        Err(RecvTimeoutError::Disconnected) => break,
                    }
                    continue;
                }
            }
        }

        while let Ok(cmd) = cmd_rx.try_recv() {
            if handle_command(
                cmd,
                &app_dir,
                &mut config,
                &mut paused,
                &mut suspended_for_enroll,
                &mut prefer_default_only,
                &mut capture,
            ) {
                return;
            }
        }

        if paused || suspended_for_enroll {
            continue;
        }

        let Some(active) = capture.as_mut() else {
            continue;
        };

        let frame_len = active.detector.get_samples_per_frame();
        let mut samples_buf: Vec<f32> = Vec::with_capacity(frame_len * 2);
        let mut pre_roll: VecDeque<Vec<f32>> = VecDeque::with_capacity(PRE_ROLL_FRAMES + 1);
        let mut recent_activity: VecDeque<(bool, f32)> =
            VecDeque::with_capacity(RECENT_ACTIVITY_WINDOW + 1);
        let mut ambient_rms = 0.002f32;
        let mut active_until: Option<Instant> = None;
        let mut last_audio_packet = Instant::now();
        let mut received_packets = 0u64;
        let mut logged_live_rms = false;
        let mut best_partial: Option<(String, f32, usize)> = None;

        'stream_run: loop {
            while let Ok(cmd) = cmd_rx.try_recv() {
                let exit = handle_command(
                    cmd,
                    &app_dir,
                    &mut config,
                    &mut paused,
                    &mut suspended_for_enroll,
                    &mut prefer_default_only,
                    &mut capture,
                );
                if exit {
                    return;
                }
                break 'stream_run;
            }

            let Some(active) = capture.as_mut() else {
                break 'stream_run;
            };

            if active.errored.load(Ordering::Relaxed)
                || last_audio_packet.elapsed() > Duration::from_millis(2000)
            {
                if received_packets == 0 {
                    prefer_default_only = true;
                }
                crate::log::event(&format!(
                    "audio stream stalled or errored (packets={received_packets}, prefer_default={prefer_default_only}); reopening capture device"
                ));
                capture = None;
                break 'stream_run;
            }

            match active.audio_rx.recv_timeout(Duration::from_millis(50)) {
                Ok(chunk) => {
                    last_audio_packet = Instant::now();
                    received_packets = received_packets.saturating_add(1);
                    samples_buf.extend_from_slice(&chunk);

                    while samples_buf.len() >= frame_len {
                        let frame: Vec<f32> = samples_buf.drain(0..frame_len).collect();
                        let rms = frame_rms(&frame);
                        if !logged_live_rms && received_packets >= 20 {
                            logged_live_rms = true;
                            crate::log::event(&format!(
                                "audio stream live: packets={received_packets} sample_rms={rms:.5}"
                            ));
                        }

                        if rms > 0.00001 {
                            ambient_rms = (ambient_rms * 0.992).min(rms).max(0.0002);
                            // Also drift slowly upward if constant background noise increases
                            ambient_rms = ambient_rms * 0.998 + rms.min(ambient_rms * 1.4) * 0.002;
                        }
                        let gate_thresh = (ambient_rms * 2.5).clamp(0.0025, 0.025);
                        let is_speech_energy = rms >= gate_thresh;

                        if recent_activity.len() >= RECENT_ACTIVITY_WINDOW {
                            recent_activity.pop_front();
                        }
                        recent_activity.push_back((is_speech_energy, rms));

                        let now = Instant::now();
                        if is_speech_energy {
                            active_until = Some(now + Duration::from_millis(SPEECH_HOLD_MS));
                        }

                        let gate_open = active_until.is_some_and(|until| now < until)
                            || active.detector.get_partial_detection().is_some();

                        if !gate_open {
                            if pre_roll.len() >= PRE_ROLL_FRAMES {
                                pre_roll.pop_front();
                            }
                            pre_roll.push_back(frame);
                            continue;
                        }

                        let mut triggered_in_preroll = false;
                        while let Some(pre_frame) = pre_roll.pop_front() {
                            if let Some(kind) = process_frame_for_trigger(
                                &mut active.detector,
                                pre_frame,
                                &config,
                                &mut last_trigger,
                                &mut best_partial,
                                &recent_activity,
                                ambient_rms,
                            ) {
                                while active.audio_rx.try_recv().is_ok() {}
                                samples_buf.clear();
                                pre_roll.clear();
                                recent_activity.clear();
                                active_until = None;
                                let _ = trigger_tx.send(kind);
                                triggered_in_preroll = true;
                                break;
                            }
                        }
                        if triggered_in_preroll {
                            break;
                        }

                        if let Some(kind) = process_frame_for_trigger(
                            &mut active.detector,
                            frame,
                            &config,
                            &mut last_trigger,
                            &mut best_partial,
                            &recent_activity,
                            ambient_rms,
                        ) {
                            while active.audio_rx.try_recv().is_ok() {}
                            samples_buf.clear();
                            pre_roll.clear();
                            recent_activity.clear();
                            active_until = None;
                            let _ = trigger_tx.send(kind);
                            break;
                        }
                    }
                }
                Err(RecvTimeoutError::Timeout) => {}
                Err(RecvTimeoutError::Disconnected) => {
                    crate::log::event("audio channel disconnected; reopening capture device");
                    capture = None;
                    break 'stream_run;
                }
            }
        }
    }
}

fn process_frame_for_trigger(
    detector: &mut Rustpotter,
    frame: Vec<f32>,
    config: &AppConfig,
    last_trigger: &mut Option<Instant>,
    best_partial: &mut Option<(String, f32, usize)>,
    recent_activity: &VecDeque<(bool, f32)>,
    ambient_rms: f32,
) -> Option<TriggerKind> {
    if let Some(detection) = detector.process_samples(frame) {
        *best_partial = None;
        let kind = match detection.name.as_str() {
            "hey_antigravity" => Some(TriggerKind::Antigravity),
            _ => None,
        };

        if let Some(kind) = kind {
            let active_frames = recent_activity.iter().filter(|&&(a, _)| a).count();
            let peak_rms = recent_activity
                .iter()
                .map(|&(_, r)| r)
                .fold(0.0f32, f32::max);

            if active_frames < MIN_ACTIVE_SPEECH_FRAMES || peak_rms < MIN_SPEECH_PEAK_RMS {
                crate::log::event(&format!(
                    "suppressed transient/quiet match '{}': score={:.3} avg={:.3} active_frames={}/{} peak_rms={:.4} ambient={:.4}",
                    detection.name,
                    detection.score,
                    detection.avg_score,
                    active_frames,
                    MIN_ACTIVE_SPEECH_FRAMES,
                    peak_rms,
                    ambient_rms
                ));
                detector.reset();
                return None;
            }

            let now = Instant::now();
            let cooldown = Duration::from_millis(config.cooldown_ms);
            let allowed = last_trigger.is_none_or(|prev| now.duration_since(prev) >= cooldown);
            crate::log::event(&format!(
                "wakeword '{}' score={:.3} avg={:.3} counter={} active_frames={} peak_rms={:.4} allowed={}",
                detection.name,
                detection.score,
                detection.avg_score,
                detection.counter,
                active_frames,
                peak_rms,
                allowed
            ));
            if allowed {
                *last_trigger = Some(now);
                detector.reset();
                return Some(kind);
            }
        }
        return None;
    }

    if let Some(p) = detector.get_partial_detection() {
        let replace = best_partial
            .as_ref()
            .is_none_or(|(_, s, c)| p.score > *s || p.counter > *c);
        if replace {
            *best_partial = Some((p.name.clone(), p.score, p.counter));
        }
    } else if let Some((name, score, counter)) = best_partial.take() {
        crate::log::event(&format!(
            "partial discarded: '{name}' max_score={score:.3} counter={counter}/{}",
            config.min_scores
        ));
    }

    None
}

fn frame_rms(samples: &[f32]) -> f32 {
    if samples.is_empty() {
        return 0.0;
    }
    let sum_sq: f32 = samples.iter().map(|&s| s * s).sum();
    (sum_sq / samples.len() as f32).sqrt()
}

/// Returns `true` when the detector loop should shut down.
fn handle_command(
    cmd: AudioCommand,
    app_dir: &Path,
    config: &mut AppConfig,
    paused: &mut bool,
    suspended_for_enroll: &mut bool,
    prefer_default_only: &mut bool,
    capture: &mut Option<ActiveCapture>,
) -> bool {
    match cmd {
        AudioCommand::SetPaused(p) => {
            *paused = p;
            if let Some(active) = capture.as_mut() {
                if *paused {
                    let _ = active.stream.pause();
                } else {
                    active.detector.reset();
                    while active.audio_rx.try_recv().is_ok() {}
                    if active.stream.play().is_err() {
                        *capture = None;
                    }
                }
            }
            false
        }
        AudioCommand::SuspendForEnroll => {
            *suspended_for_enroll = true;
            *capture = None;
            false
        }
        AudioCommand::ResumeFromEnroll => {
            *suspended_for_enroll = false;
            *config = AppConfig::load_or_create(app_dir);
            *capture = if *paused {
                None
            } else {
                match try_start_capture(app_dir, config, *prefer_default_only) {
                    Ok(active) => Some(active),
                    Err(err) => {
                        crate::log::event(&format!("resume capture after enroll failed: {err}"));
                        None
                    }
                }
            };
            false
        }
        AudioCommand::Reload => {
            *config = AppConfig::load_or_create(app_dir);
            if *suspended_for_enroll {
                return false;
            }
            *capture = None;
            if !*paused {
                match try_start_capture(app_dir, config, *prefer_default_only) {
                    Ok(active) => *capture = Some(active),
                    Err(err) => crate::log::event(&format!("reload capture failed: {err}")),
                }
            }
            false
        }
        AudioCommand::Shutdown => {
            *capture = None;
            true
        }
    }
}

pub fn build_rustpotter_detector(
    config: &AppConfig,
    sample_rate: u32,
    model_dir: &Path,
) -> Result<Rustpotter, String> {
    let mut rp_cfg = RustpotterConfig::default();
    rp_cfg.fmt.sample_rate = sample_rate as usize;
    rp_cfg.fmt.channels = 1;
    rp_cfg.fmt.sample_format = RpSampleFormat::F32;

    // Gate out transient/unrelated noises using the averaged 5-sample template,
    // require median (P50) agreement across enrolled samples, and keep a tighter
    // DTW band + score_ref=0.22 so random room sounds do not match.
    rp_cfg.detector.avg_threshold = DETECTOR_AVG_THRESHOLD;
    rp_cfg.detector.band_size = DETECTOR_BAND_SIZE;
    rp_cfg.detector.score_ref = DETECTOR_SCORE_REF;
    rp_cfg.detector.threshold = config.threshold;
    rp_cfg.detector.min_scores = config.min_scores;
    rp_cfg.detector.eager = true;
    rp_cfg.detector.score_mode = ScoreMode::P50;
    rp_cfg.detector.vad_mode = None;

    rp_cfg.filters.gain_normalizer.enabled = false;

    let mut detector = Rustpotter::new(&rp_cfg)?;

    let antigravity_path = model_dir.join(ANTIGRAVITY_MODEL_FILE);
    let antigravity_bytes = std::fs::read(&antigravity_path)
        .map_err(|e| format!("Failed to read {}: {e}", antigravity_path.display()))?;
    detector.add_wakeword_from_buffer("hey_antigravity", &antigravity_bytes)?;

    Ok(detector)
}

pub fn open_mono_capture_stream(
    tx: SyncSender<Vec<f32>>,
) -> Result<(cpal::Stream, u32), String> {
    let (stream, rate, _info) =
        open_mono_capture_stream_inner(tx, Arc::new(AtomicBool::new(false)), false)?;
    Ok((stream, rate))
}

fn open_mono_capture_stream_inner(
    tx: SyncSender<Vec<f32>>,
    errored: Arc<AtomicBool>,
    prefer_default_only: bool,
) -> Result<(cpal::Stream, u32, String), String> {
    let host = cpal::default_host();
    let device = host
        .default_input_device()
        .ok_or_else(|| "No default audio input device available".to_string())?;
    let device_name = device.to_string();

    let candidates = collect_candidate_configs(&device, prefer_default_only)?;
    let mut last_err = "No compatible audio capture configuration succeeded".to_string();

    for cfg in candidates {
        let rate = cfg.sample_rate();
        let channels = cfg.channels();
        let fmt = cfg.sample_format();
        match build_mono_stream_for_config(&device, cfg, tx.clone(), errored.clone()) {
            Ok(stream) => {
                let info = format!("'{device_name}' @ {rate} Hz, {channels} ch, {fmt:?}");
                return Ok((stream, rate, info));
            }
            Err(err) => last_err = err,
        }
    }

    Err(last_err)
}

fn format_priority(fmt: CpalSampleFormat) -> u8 {
    match fmt {
        CpalSampleFormat::F32 => 0,
        CpalSampleFormat::I16 => 1,
        CpalSampleFormat::I32 => 2,
        CpalSampleFormat::U16 => 3,
        CpalSampleFormat::I8 => 4,
        CpalSampleFormat::U8 => 5,
        _ => 9,
    }
}

fn is_supported_sample_format(fmt: CpalSampleFormat) -> bool {
    matches!(
        fmt,
        CpalSampleFormat::F32
            | CpalSampleFormat::I16
            | CpalSampleFormat::I32
            | CpalSampleFormat::U16
            | CpalSampleFormat::I8
            | CpalSampleFormat::U8
    )
}

fn collect_candidate_configs(
    device: &cpal::Device,
    prefer_default_only: bool,
) -> Result<Vec<SupportedStreamConfig>, String> {
    let mut candidates: Vec<SupportedStreamConfig> = Vec::new();

    if !prefer_default_only {
        if let Ok(ranges) = device.supported_input_configs() {
            let mut all_ranges: Vec<_> = ranges
                .filter(|r| is_supported_sample_format(r.sample_format()))
                .collect();

            // 1. Prefer native 16kHz mono first, then 16kHz multi-channel
            all_ranges.sort_by_key(|r| {
                (
                    r.channels() != 1,
                    r.channels(),
                    format_priority(r.sample_format()),
                )
            });

            for r in &all_ranges {
                if let Some(cfg) = r.try_with_sample_rate(TARGET_SAMPLE_RATE) {
                    push_unique_config(&mut candidates, cfg);
                }
            }
        }
    }

    // 2. Fallback to WASAPI/OS default shared-mode mix format (e.g. 48kHz stereo F32)
    if let Ok(default_cfg) = device.default_input_config() {
        if is_supported_sample_format(default_cfg.sample_format()) {
            push_unique_config(&mut candidates, default_cfg);
        }
    }

    // 3. Last-resort fallback across any supported config
    if let Ok(ranges) = device.supported_input_configs() {
        for r in ranges {
            if !is_supported_sample_format(r.sample_format()) {
                continue;
            }
            let cfg = r
                .try_with_standard_sample_rate()
                .unwrap_or_else(|| r.with_max_sample_rate());
            push_unique_config(&mut candidates, cfg);
        }
    }

    if candidates.is_empty() {
        return Err("Audio input device reported no usable stream configurations".to_string());
    }

    Ok(candidates)
}

fn push_unique_config(list: &mut Vec<SupportedStreamConfig>, cfg: SupportedStreamConfig) {
    let exists = list.iter().any(|existing| {
        existing.sample_rate() == cfg.sample_rate()
            && existing.channels() == cfg.channels()
            && existing.sample_format() == cfg.sample_format()
    });
    if !exists {
        list.push(cfg);
    }
}

fn build_mono_stream_for_config(
    device: &cpal::Device,
    cfg: SupportedStreamConfig,
    tx: SyncSender<Vec<f32>>,
    errored: Arc<AtomicBool>,
) -> Result<cpal::Stream, String> {
    let stream_cfg = StreamConfig {
        channels: cfg.channels(),
        sample_rate: cfg.sample_rate(),
        buffer_size: BufferSize::Default,
    };

    match cfg.sample_format() {
        CpalSampleFormat::F32 => build_typed_mono_stream::<f32>(device, stream_cfg, tx, errored),
        CpalSampleFormat::I16 => build_typed_mono_stream::<i16>(device, stream_cfg, tx, errored),
        CpalSampleFormat::I32 => build_typed_mono_stream::<i32>(device, stream_cfg, tx, errored),
        CpalSampleFormat::U16 => build_typed_mono_stream::<u16>(device, stream_cfg, tx, errored),
        CpalSampleFormat::I8 => build_typed_mono_stream::<i8>(device, stream_cfg, tx, errored),
        CpalSampleFormat::U8 => build_typed_mono_stream::<u8>(device, stream_cfg, tx, errored),
        other => Err(format!("Unsupported input sample format: {other:?}")),
    }
}

fn is_recoverable_stream_error(kind: ErrorKind) -> bool {
    matches!(
        kind,
        ErrorKind::Xrun | ErrorKind::DeviceChanged | ErrorKind::RealtimeDenied
    )
}

fn build_typed_mono_stream<T>(
    device: &cpal::Device,
    stream_cfg: StreamConfig,
    tx: SyncSender<Vec<f32>>,
    errored: Arc<AtomicBool>,
) -> Result<cpal::Stream, String>
where
    T: SizedSample,
    f32: FromSample<T>,
{
    let channels = stream_cfg.channels.max(1) as usize;
    let logged_xrun = AtomicBool::new(false);

    device
        .build_input_stream(
            stream_cfg,
            move |data: &[T], _: &cpal::InputCallbackInfo| {
                let mono: Vec<f32> = if channels == 1 {
                    data.iter().map(|&s| f32::from_sample(s)).collect()
                } else {
                    data.chunks_exact(channels)
                        .map(|frame| {
                            let sum: f32 = frame.iter().map(|&s| f32::from_sample(s)).sum();
                            sum / channels as f32
                        })
                        .collect()
                };
                if !mono.is_empty() {
                    if let Err(TrySendError::Full(_)) = tx.try_send(mono) {
                        // Drop overflow frame cleanly rather than stalling the audio thread.
                    }
                }
            },
            move |err| {
                let kind = err.kind();
                if is_recoverable_stream_error(kind) {
                    if !matches!(kind, ErrorKind::Xrun | ErrorKind::RealtimeDenied)
                        || !logged_xrun.swap(true, Ordering::Relaxed)
                    {
                        crate::log::event(&format!(
                            "cpal recoverable input notice ({kind:?}): {err}"
                        ));
                    }
                    return;
                }
                errored.store(true, Ordering::Relaxed);
                crate::log::event(&format!("cpal fatal input stream error ({kind:?}): {err}"));
            },
            None,
        )
        .map_err(|e| format!("Failed to build audio input stream: {e}"))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn xrun_and_device_changed_do_not_kill_stream() {
        assert!(is_recoverable_stream_error(ErrorKind::Xrun));
        assert!(is_recoverable_stream_error(ErrorKind::DeviceChanged));
        assert!(is_recoverable_stream_error(ErrorKind::RealtimeDenied));
        assert!(!is_recoverable_stream_error(ErrorKind::StreamInvalidated));
        assert!(!is_recoverable_stream_error(ErrorKind::DeviceNotAvailable));
        assert!(!is_recoverable_stream_error(ErrorKind::PermissionDenied));
    }
}

