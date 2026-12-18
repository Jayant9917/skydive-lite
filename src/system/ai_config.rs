use std::fmt;
use std::fs;
use std::path::{Path, PathBuf};
use std::ptr;
use std::slice;

use serde::{Deserialize, Serialize};
use windows::Win32::Foundation::{HLOCAL, LocalFree};
use windows::Win32::Security::Cryptography::{
    CryptProtectData, CryptUnprotectData, CRYPTPROTECT_UI_FORBIDDEN, CRYPT_INTEGER_BLOB,
};

pub const GROQ_CHAT_URL: &str = "https://api.groq.com/openai/v1/chat/completions";
pub const GROQ_AUDIO_URL: &str = "https://api.groq.com/openai/v1/audio/transcriptions";
pub const OPENROUTER_CHAT_URL: &str = "https://openrouter.ai/api/v1/chat/completions";

pub const DEFAULT_GROQ_VISION_MODEL: &str = "qwen/qwen3.8-27b";
pub const DEFAULT_GROQ_TEXT_MODEL: &str = "llama-3.3-70b-versatile";
pub const DEFAULT_GROQ_WHISPER_MODEL: &str = "whisper-large-v3-turbo";
pub const DEFAULT_OPENROUTER_MODEL: &str = "openrouter/free";

/// Zeroize-on-drop wrapper around a plaintext API key that redacts `Debug`.
#[derive(Clone, Default)]
pub struct SecretKey {
    raw: String,
}

impl SecretKey {
    pub fn new(raw: impl Into<String>) -> Self {
        Self {
            raw: raw.into().trim().to_string(),
        }
    }

    pub fn is_empty(&self) -> bool {
        self.raw.is_empty()
    }

    pub fn expose(&self) -> &str {
        &self.raw
    }
}

impl fmt::Debug for SecretKey {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        if self.raw.is_empty() {
            f.write_str("SecretKey(<empty>)")
        } else {
            f.write_str("SecretKey([REDACTED])")
        }
    }
}

impl Drop for SecretKey {
    fn drop(&mut self) {
        unsafe {
            let bytes = self.raw.as_bytes_mut();
            for b in bytes.iter_mut() {
                ptr::write_volatile(b, 0);
            }
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum ProviderPreset {
    Groq,
    OpenRouter,
    Custom,
}

impl Default for ProviderPreset {
    fn default() -> Self {
        Self::Groq
    }
}

impl ProviderPreset {
    pub fn label(self) -> &'static str {
        match self {
            Self::Groq => "Groq",
            Self::OpenRouter => "OpenRouter",
            Self::Custom => "Custom",
        }
    }
}

#[derive(Debug, Clone)]
pub struct LlmTarget {
    pub provider: ProviderPreset,
    pub endpoint: String,
    pub api_key: SecretKey,
    pub vision_model: String,
    pub text_model: String,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(default)]
pub struct AiConfig {
    pub provider: ProviderPreset,
    pub chat_endpoint: String,
    pub audio_endpoint: String,
    pub vision_model: String,
    pub text_model: String,
    pub openrouter_vision_model: String,
    pub openrouter_text_model: String,
    pub whisper_model: String,
    // Legacy single-slot field kept for automatic migration.
    pub api_key_dpapi_b64: String,
    pub groq_key_dpapi_b64: String,
    pub openrouter_key_dpapi_b64: String,
    pub speech_language: String,
    pub reply_language: String,
    pub vad_silence_ms: u64,
    pub auto_failover: bool,
    pub hotkey_display: String,
    pub wake_words: Vec<String>,
    pub max_turns: usize,
    pub max_jpeg_width: u32,
    pub jpeg_quality: u8,
    pub takeover_px: i32,
    pub default_font_size: f32,
    pub confirm_destructive: bool,
    pub tts_enabled: bool,
    pub voice_barge_in: bool,
    pub start_notch_only: bool,
}

impl Default for AiConfig {
    fn default() -> Self {
        Self {
            provider: ProviderPreset::Groq,
            chat_endpoint: GROQ_CHAT_URL.to_string(),
            audio_endpoint: GROQ_AUDIO_URL.to_string(),
            vision_model: DEFAULT_GROQ_VISION_MODEL.to_string(),
            text_model: DEFAULT_GROQ_TEXT_MODEL.to_string(),
            openrouter_vision_model: DEFAULT_OPENROUTER_MODEL.to_string(),
            openrouter_text_model: DEFAULT_OPENROUTER_MODEL.to_string(),
            whisper_model: DEFAULT_GROQ_WHISPER_MODEL.to_string(),
            api_key_dpapi_b64: String::new(),
            groq_key_dpapi_b64: String::new(),
            openrouter_key_dpapi_b64: String::new(),
            speech_language: "en".to_string(),
            reply_language: "English".to_string(),
            vad_silence_ms: 650,
            auto_failover: true,
            hotkey_display: "Ctrl+Space".to_string(),
            wake_words: vec![
                "neo".to_string(),
                "hey neo".to_string(),
                "listen neo".to_string(),
                "ok neo".to_string(),
                "stop neo".to_string(),
            ],
            max_turns: 8,
            max_jpeg_width: 896,
            jpeg_quality: 72,
            takeover_px: 16,
            default_font_size: 14.0,
            confirm_destructive: true,
            tts_enabled: true,
            voice_barge_in: false,
            start_notch_only: false,
        }
    }
}

impl AiConfig {
    pub fn default_path() -> PathBuf {
        let base = std::env::var_os("LOCALAPPDATA")
            .map(PathBuf::from)
            .unwrap_or_else(std::env::temp_dir);
        base.join("MacStyle").join("ai_config.json")
    }

    pub fn load_or_default() -> Self {
        Self::load_from(&Self::default_path()).unwrap_or_default()
    }

    pub fn load_from(path: &Path) -> Option<Self> {
        let data = fs::read_to_string(path).ok()?;
        let mut cfg = serde_json::from_str::<Self>(&data).ok()?;
        if cfg.vision_model == "meta-llama/llama-4-scout-17b-16e-instruct" {
            cfg.vision_model = DEFAULT_GROQ_VISION_MODEL.to_string();
        }
        // Auto-migrate legacy single key slot without losing user credentials.
        if !cfg.api_key_dpapi_b64.is_empty()
            && cfg.groq_key_dpapi_b64.is_empty()
            && cfg.openrouter_key_dpapi_b64.is_empty()
        {
            if let Some(plain) = unprotect_b64(&cfg.api_key_dpapi_b64) {
                if plain.expose().starts_with("sk-or-") {
                    cfg.openrouter_key_dpapi_b64 = cfg.api_key_dpapi_b64.clone();
                } else {
                    cfg.groq_key_dpapi_b64 = cfg.api_key_dpapi_b64.clone();
                }
            }
        }
        Some(cfg)
    }

    pub fn save(&self) -> Result<(), String> {
        self.save_to(&Self::default_path())
    }

    pub fn save_to(&self, path: &Path) -> Result<(), String> {
        if let Some(parent) = path.parent() {
            fs::create_dir_all(parent).map_err(|e| format!("create_dir_all: {e}"))?;
        }
        let json = serde_json::to_string_pretty(self).map_err(|e| format!("serialize: {e}"))?;
        fs::write(path, json).map_err(|e| format!("write: {e}"))
    }

    /// Detects provider by key prefix (`sk-or-` -> OpenRouter, `gsk_` -> Groq) and stores DPAPI ciphertext.
    pub fn set_api_key(&mut self, key: &SecretKey) -> Result<ProviderPreset, String> {
        if key.is_empty() {
            self.api_key_dpapi_b64.clear();
            self.groq_key_dpapi_b64.clear();
            self.openrouter_key_dpapi_b64.clear();
            return Ok(self.provider);
        }
        let encrypted = dpapi_protect(key.expose().as_bytes())?;
        let b64 = base64_encode(&encrypted);
        if key.expose().starts_with("sk-or-") {
            self.openrouter_key_dpapi_b64 = b64;
            if self.groq_key_dpapi_b64.is_empty() {
                self.apply_provider_preset(ProviderPreset::OpenRouter);
            }
            Ok(ProviderPreset::OpenRouter)
        } else {
            self.groq_key_dpapi_b64 = b64;
            if self.openrouter_key_dpapi_b64.is_empty() {
                self.apply_provider_preset(ProviderPreset::Groq);
            }
            Ok(ProviderPreset::Groq)
        }
    }

    pub fn resolve_groq_key(&self) -> SecretKey {
        if let Some(k) = unprotect_b64(&self.groq_key_dpapi_b64) {
            return k;
        }
        if let Ok(val) = std::env::var("GROQ_API_KEY") {
            let s = SecretKey::new(val);
            if !s.is_empty() {
                return s;
            }
        }
        SecretKey::default()
    }

    pub fn resolve_openrouter_key(&self) -> SecretKey {
        if let Some(k) = unprotect_b64(&self.openrouter_key_dpapi_b64) {
            return k;
        }
        if let Ok(val) = std::env::var("OPENROUTER_API_KEY") {
            let s = SecretKey::new(val);
            if !s.is_empty() {
                return s;
            }
        }
        SecretKey::default()
    }

    pub fn resolve_api_key(&self) -> SecretKey {
        match self.provider {
            ProviderPreset::Groq => {
                let k = self.resolve_groq_key();
                if !k.is_empty() {
                    k
                } else {
                    self.resolve_openrouter_key()
                }
            }
            ProviderPreset::OpenRouter => {
                let k = self.resolve_openrouter_key();
                if !k.is_empty() {
                    k
                } else {
                    self.resolve_groq_key()
                }
            }
            ProviderPreset::Custom => {
                let g = self.resolve_groq_key();
                if !g.is_empty() {
                    g
                } else {
                    self.resolve_openrouter_key()
                }
            }
        }
    }

    pub fn has_any_key(&self) -> bool {
        !self.resolve_groq_key().is_empty() || !self.resolve_openrouter_key().is_empty()
    }

    pub fn active_llm_target(&self) -> Option<LlmTarget> {
        self.target_for_provider(self.provider)
            .or_else(|| self.backup_llm_target())
    }

    pub fn backup_llm_target(&self) -> Option<LlmTarget> {
        match self.provider {
            ProviderPreset::Groq => self.target_for_provider(ProviderPreset::OpenRouter),
            ProviderPreset::OpenRouter => self.target_for_provider(ProviderPreset::Groq),
            ProviderPreset::Custom => self
                .target_for_provider(ProviderPreset::OpenRouter)
                .or_else(|| self.target_for_provider(ProviderPreset::Groq)),
        }
    }

    fn target_for_provider(&self, preset: ProviderPreset) -> Option<LlmTarget> {
        match preset {
            ProviderPreset::Groq => {
                let key = self.resolve_groq_key();
                if key.is_empty() {
                    return None;
                }
                Some(LlmTarget {
                    provider: ProviderPreset::Groq,
                    endpoint: GROQ_CHAT_URL.to_string(),
                    api_key: key,
                    vision_model: self.vision_model.clone(),
                    text_model: self.text_model.clone(),
                })
            }
            ProviderPreset::OpenRouter => {
                let key = self.resolve_openrouter_key();
                if key.is_empty() {
                    return None;
                }
                Some(LlmTarget {
                    provider: ProviderPreset::OpenRouter,
                    endpoint: OPENROUTER_CHAT_URL.to_string(),
                    api_key: key,
                    vision_model: self.openrouter_vision_model.clone(),
                    text_model: self.openrouter_text_model.clone(),
                })
            }
            ProviderPreset::Custom => {
                let key = self.resolve_api_key();
                if key.is_empty() {
                    return None;
                }
                Some(LlmTarget {
                    provider: ProviderPreset::Custom,
                    endpoint: self.chat_endpoint.clone(),
                    api_key: key,
                    vision_model: self.vision_model.clone(),
                    text_model: self.text_model.clone(),
                })
            }
        }
    }

    pub fn apply_provider_preset(&mut self, preset: ProviderPreset) {
        self.provider = preset;
        match preset {
            ProviderPreset::Groq => {
                self.chat_endpoint = GROQ_CHAT_URL.to_string();
            }
            ProviderPreset::OpenRouter => {
                self.chat_endpoint = OPENROUTER_CHAT_URL.to_string();
            }
            ProviderPreset::Custom => {}
        }
    }
}

fn unprotect_b64(b64: &str) -> Option<SecretKey> {
    if b64.is_empty() {
        return None;
    }
    let cipher = base64_decode(b64).ok()?;
    let plain = dpapi_unprotect(&cipher).ok()?;
    let s = String::from_utf8(plain).ok()?;
    let secret = SecretKey::new(s);
    if secret.is_empty() {
        None
    } else {
        Some(secret)
    }
}

pub fn dpapi_protect(plaintext: &[u8]) -> Result<Vec<u8>, String> {
    if plaintext.is_empty() {
        return Ok(Vec::new());
    }
    let input = CRYPT_INTEGER_BLOB {
        cbData: plaintext.len() as u32,
        pbData: plaintext.as_ptr() as *mut u8,
    };
    let mut output = CRYPT_INTEGER_BLOB::default();
    unsafe {
        CryptProtectData(
            &input,
            None,
            None,
            None,
            None,
            CRYPTPROTECT_UI_FORBIDDEN,
            &mut output,
        )
        .map_err(|e| format!("CryptProtectData failed: {e}"))?;

        let bytes = slice::from_raw_parts(output.pbData, output.cbData as usize).to_vec();
        let _ = LocalFree(HLOCAL(output.pbData as *mut _));
        Ok(bytes)
    }
}

pub fn dpapi_unprotect(ciphertext: &[u8]) -> Result<Vec<u8>, String> {
    if ciphertext.is_empty() {
        return Ok(Vec::new());
    }
    let input = CRYPT_INTEGER_BLOB {
        cbData: ciphertext.len() as u32,
        pbData: ciphertext.as_ptr() as *mut u8,
    };
    let mut output = CRYPT_INTEGER_BLOB::default();
    unsafe {
        CryptUnprotectData(
            &input,
            None,
            None,
            None,
            None,
            CRYPTPROTECT_UI_FORBIDDEN,
            &mut output,
        )
        .map_err(|e| format!("CryptUnprotectData failed: {e}"))?;

        let bytes = slice::from_raw_parts(output.pbData, output.cbData as usize).to_vec();
        for b in slice::from_raw_parts_mut(output.pbData, output.cbData as usize) {
            ptr::write_volatile(b, 0);
        }
        let _ = LocalFree(HLOCAL(output.pbData as *mut _));
        Ok(bytes)
    }
}

const B64_TABLE: &[u8; 64] = b"ABCDEFGHIJKLMNOPQRSTUVWXYZabcdefghijklmnopqrstuvwxyz0123456789+/";

pub fn base64_encode(input: &[u8]) -> String {
    let mut out = String::with_capacity((input.len() + 2) / 3 * 4);
    for chunk in input.chunks(3) {
        let b0 = chunk[0] as u32;
        let b1 = if chunk.len() > 1 { chunk[1] as u32 } else { 0 };
        let b2 = if chunk.len() > 2 { chunk[2] as u32 } else { 0 };
        let triple = (b0 << 16) | (b1 << 8) | b2;

        out.push(B64_TABLE[((triple >> 18) & 0x3F) as usize] as char);
        out.push(B64_TABLE[((triple >> 12) & 0x3F) as usize] as char);
        out.push(if chunk.len() > 1 {
            B64_TABLE[((triple >> 6) & 0x3F) as usize] as char
        } else {
            '='
        });
        out.push(if chunk.len() > 2 {
            B64_TABLE[(triple & 0x3F) as usize] as char
        } else {
            '='
        });
    }
    out
}

pub fn base64_decode(input: &str) -> Result<Vec<u8>, String> {
    let bytes: Vec<u8> = input
        .bytes()
        .filter(|b| !b.is_ascii_whitespace())
        .collect();
    if bytes.len() % 4 != 0 {
        return Err("invalid base64 length".to_string());
    }
    let mut out = Vec::with_capacity(bytes.len() / 4 * 3);
    for chunk in bytes.chunks(4) {
        let v0 = b64_val(chunk[0])?;
        let v1 = b64_val(chunk[1])?;
        let v2 = if chunk[2] == b'=' { 0 } else { b64_val(chunk[2])? };
        let v3 = if chunk[3] == b'=' { 0 } else { b64_val(chunk[3])? };
        let triple = ((v0 as u32) << 18) | ((v1 as u32) << 12) | ((v2 as u32) << 6) | (v3 as u32);
        out.push(((triple >> 16) & 0xFF) as u8);
        if chunk[2] != b'=' {
            out.push(((triple >> 8) & 0xFF) as u8);
        }
        if chunk[3] != b'=' {
            out.push((triple & 0xFF) as u8);
        }
    }
    Ok(out)
}

fn b64_val(b: u8) -> Result<u8, String> {
    match b {
        b'A'..=b'Z' => Ok(b - b'A'),
        b'a'..=b'z' => Ok(b - b'a' + 26),
        b'0'..=b'9' => Ok(b - b'0' + 52),
        b'+' => Ok(62),
        b'/' => Ok(63),
        _ => Err(format!("invalid base64 byte: {b}")),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn secret_key_redacts_debug() {
        let key = SecretKey::new("gsk_super_secret_value");
        let dbg = format!("{key:?}");
        assert_eq!(dbg, "SecretKey([REDACTED])");
        assert!(!dbg.contains("gsk_super"));
    }

    #[test]
    fn dpapi_and_dual_provider_key_slots_roundtrip() {
        let dir = std::env::temp_dir().join(format!("mac_style_ai_test_{}", std::process::id()));
        let path = dir.join("ai_config.json");
        let mut cfg = AiConfig::default();

        let groq = SecretKey::new("gsk_test_roundtrip_12345");
        let or_key = SecretKey::new("sk-or-v1-test_openrouter_98765");
        assert_eq!(cfg.set_api_key(&groq).expect("groq"), ProviderPreset::Groq);
        assert_eq!(
            cfg.set_api_key(&or_key).expect("openrouter"),
            ProviderPreset::OpenRouter
        );
        cfg.save_to(&path).expect("save config");

        let raw_json = fs::read_to_string(&path).expect("read json");
        assert!(!raw_json.contains("gsk_test_roundtrip_12345"));
        assert!(!raw_json.contains("sk-or-v1-test_openrouter_98765"));

        let loaded = AiConfig::load_from(&path).expect("load config");
        assert_eq!(loaded.resolve_groq_key().expose(), "gsk_test_roundtrip_12345");
        assert_eq!(
            loaded.resolve_openrouter_key().expose(),
            "sk-or-v1-test_openrouter_98765"
        );
        assert_eq!(loaded.provider, ProviderPreset::Groq);
        assert_eq!(
            loaded.backup_llm_target().expect("backup").provider,
            ProviderPreset::OpenRouter
        );

        let _ = fs::remove_dir_all(&dir);
    }

    #[test]
    fn base64_roundtrip() {
        let sample = b"hello Neo assistant!";
        let encoded = base64_encode(sample);
        let decoded = base64_decode(&encoded).expect("decode");
        assert_eq!(decoded, sample);
    }
}
