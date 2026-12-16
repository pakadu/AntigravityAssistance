use std::fs;
use std::path::{Path, PathBuf};

pub const CONFIG_FILE_NAME: &str = "config.ini";
pub const ANTIGRAVITY_MODEL_FILE: &str = "hey_antigravity.rpw";

pub const DEFAULT_CONFIG_INI: &str = "\
Threshold=0.5\r\n\
MinScores=8\r\n\
CooldownMs=2000\r\n\
SoundVolume=0.35\r\n";

#[derive(Debug, Clone, PartialEq)]
pub struct AppConfig {
    pub threshold: f32,
    pub min_scores: usize,
    pub cooldown_ms: u64,
    pub sound_volume: f32,
}

impl Default for AppConfig {
    fn default() -> Self {
        Self {
            threshold: 0.5,
            min_scores: 8,
            cooldown_ms: 2000,
            sound_volume: 0.35,
        }
    }
}

impl AppConfig {
    pub fn load_or_create(dir: &Path) -> Self {
        let path = dir.join(CONFIG_FILE_NAME);
        if !path.exists() {
            let _ = fs::write(&path, DEFAULT_CONFIG_INI);
            return Self::default();
        }

        match fs::read_to_string(&path) {
            Ok(contents) => Self::parse(&contents),
            Err(_) => Self::default(),
        }
    }

    pub fn parse(contents: &str) -> Self {
        let mut cfg = Self::default();
        let cleaned = contents.strip_prefix('\u{feff}').unwrap_or(contents);

        for raw_line in cleaned.lines() {
            let line = raw_line.trim();
            if line.is_empty()
                || line.starts_with(';')
                || line.starts_with('#')
                || (line.starts_with('[') && line.ends_with(']'))
            {
                continue;
            }

            let Some((raw_key, raw_val)) = line.split_once('=') else {
                continue;
            };

            let key = raw_key.trim().to_ascii_lowercase();
            let val = strip_optional_quotes(raw_val.trim());

            match key.as_str() {
                "threshold" => {
                    if let Ok(v) = val.parse::<f32>() {
                        if v.is_finite() && (0.0..=1.0).contains(&v) {
                            cfg.threshold = v;
                        }
                    }
                }
                "minscores" => {
                    if let Ok(v) = val.parse::<usize>() {
                        if v >= 1 {
                            cfg.min_scores = v;
                        }
                    }
                }
                "cooldownms" => {
                    if let Ok(v) = val.parse::<u64>() {
                        cfg.cooldown_ms = v;
                    }
                }
                "soundvolume" => {
                    if let Ok(v) = val.parse::<f32>() {
                        if v.is_finite() && (0.0..=1.0).contains(&v) {
                            cfg.sound_volume = v;
                        }
                    }
                }
                _ => {}
            }
        }

        cfg
    }
}

fn strip_optional_quotes(s: &str) -> &str {
    if s.len() >= 2
        && ((s.starts_with('"') && s.ends_with('"')) || (s.starts_with('\'') && s.ends_with('\'')))
    {
        &s[1..s.len() - 1]
    } else {
        s
    }
}

pub fn exe_dir() -> PathBuf {
    std::env::current_exe()
        .ok()
        .and_then(|p| p.parent().map(Path::to_path_buf))
        .unwrap_or_else(|| PathBuf::from("."))
}

#[cfg_attr(not(windows), allow(dead_code))]
pub fn expand_env_vars(input: &str) -> String {
    #[cfg(windows)]
    {
        if let Some(expanded) = expand_env_vars_win32(input) {
            return expanded;
        }
    }
    expand_env_vars_portable(input)
}

#[cfg(windows)]
fn expand_env_vars_win32(input: &str) -> Option<String> {
    use windows::core::PCWSTR;
    use windows::Win32::System::Environment::ExpandEnvironmentStringsW;

    let mut wide: Vec<u16> = input.encode_utf16().chain(std::iter::once(0)).collect();
    let required = unsafe { ExpandEnvironmentStringsW(PCWSTR(wide.as_ptr()), None) };
    if required == 0 {
        return None;
    }
    let mut dst = vec![0u16; required as usize];
    let written = unsafe { ExpandEnvironmentStringsW(PCWSTR(wide.as_ptr()), Some(&mut dst)) };
    if written == 0 || written as usize > dst.len() {
        return None;
    }
    let len = (written as usize).saturating_sub(1);
    let _ = &mut wide;
    Some(String::from_utf16_lossy(&dst[..len]))
}

pub fn expand_env_vars_portable(input: &str) -> String {
    let mut out = String::with_capacity(input.len());
    let bytes = input.as_bytes();
    let mut i = 0;

    while i < bytes.len() {
        if bytes[i] == b'%' {
            if let Some(rel_end) = input[i + 1..].find('%') {
                let var_name = &input[i + 1..i + 1 + rel_end];
                if !var_name.is_empty() {
                    if let Some(val) = lookup_env_case_insensitive(var_name) {
                        out.push_str(&val);
                        i += rel_end + 2;
                        continue;
                    }
                }
            }
        }
        let ch = input[i..].chars().next().unwrap();
        out.push(ch);
        i += ch.len_utf8();
    }

    out
}

fn lookup_env_case_insensitive(name: &str) -> Option<String> {
    if let Ok(val) = std::env::var(name) {
        return Some(val);
    }
    std::env::vars()
        .find(|(k, _)| k.eq_ignore_ascii_case(name))
        .map(|(_, v)| v)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parses_default_ini_exactly() {
        let cfg = AppConfig::parse(DEFAULT_CONFIG_INI);
        assert_eq!(cfg, AppConfig::default());
    }

    #[test]
    fn handles_bom_comments_sections_quotes_and_case() {
        let ini = "\u{feff}\
; leading comment\r\n\
# hash comment\r\n\
[General]\r\n\
threshold = 0.62\r\n\
MINSCORES=\"10\"\r\n\
CooldownMs='1500'\r\n\
SoundVolume='0.42'\r\n\
OperaGxPath=\"C:\\Custom\\opera.exe\"\r\n";

        let cfg = AppConfig::parse(ini);
        assert!((cfg.threshold - 0.62).abs() < 1e-6);
        assert_eq!(cfg.min_scores, 10);
        assert_eq!(cfg.cooldown_ms, 1500);
        assert!((cfg.sound_volume - 0.42).abs() < 1e-6);
    }

    #[test]
    fn creates_default_config_when_missing() {
        let tmp = std::env::temp_dir().join(format!("dva_cfg_test_{}", std::process::id()));
        let _ = fs::remove_dir_all(&tmp);
        fs::create_dir_all(&tmp).unwrap();

        let cfg = AppConfig::load_or_create(&tmp);
        assert_eq!(cfg, AppConfig::default());
        assert!(tmp.join(CONFIG_FILE_NAME).exists());

        let _ = fs::remove_dir_all(&tmp);
    }

    #[test]
    fn expands_env_vars_case_insensitively() {
        std::env::set_var("DVA_TEST_LOCALAPPDATA", r"C:\Users\Dev\AppData\Local");
        let expanded =
            expand_env_vars_portable(r"%dva_test_localappdata%\Programs\Opera GX\opera.exe");
        assert_eq!(
            expanded,
            r"C:\Users\Dev\AppData\Local\Programs\Opera GX\opera.exe"
        );
        let untouched = expand_env_vars_portable(r"%DVA_NONEXISTENT_VAR_123%\opera.exe");
        assert_eq!(untouched, r"%DVA_NONEXISTENT_VAR_123%\opera.exe");
        std::env::remove_var("DVA_TEST_LOCALAPPDATA");
    }
}
