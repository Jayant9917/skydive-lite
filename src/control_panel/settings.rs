use crate::system::ai_config::{AiConfig, ProviderPreset};

#[derive(Clone)]
pub struct PanelSettings {
    pub provider: ProviderPreset,
    pub groq_text: String,
    pub groq_vision: String,
    pub openrouter_text: String,
    pub openrouter_vision: String,
    pub whisper: String,
    pub failover: bool,
    pub language: String,
    pub silence_ms: u64,
    pub max_turns: usize,
    pub spoken_replies: bool,
    pub barge_in: bool,
    pub start_notch_only: bool,
    pub confirm_destructive: bool,
}

impl From<&AiConfig> for PanelSettings {
    fn from(config: &AiConfig) -> Self {
        Self {
            provider: config.provider,
            groq_text: config.text_model.clone(),
            groq_vision: config.vision_model.clone(),
            openrouter_text: config.openrouter_text_model.clone(),
            openrouter_vision: config.openrouter_vision_model.clone(),
            whisper: config.whisper_model.clone(),
            failover: config.auto_failover,
            language: config.speech_language.clone(),
            silence_ms: config.vad_silence_ms,
            max_turns: config.max_turns,
            spoken_replies: config.tts_enabled,
            barge_in: config.voice_barge_in,
            start_notch_only: config.start_notch_only,
            confirm_destructive: config.confirm_destructive,
        }
    }
}

impl PanelSettings {
    pub fn apply(self, current: &AiConfig) -> Result<AiConfig, String> {
        if self.provider == ProviderPreset::Custom && current.provider != ProviderPreset::Custom {
            return Err(
                "Configure a custom endpoint in the existing Rust configuration first.".into(),
            );
        }
        for model in [
            &self.groq_text,
            &self.groq_vision,
            &self.openrouter_text,
            &self.openrouter_vision,
        ] {
            if model.is_empty() || model.len() > 160 || model.chars().any(char::is_whitespace) {
                return Err("Enter valid model IDs without spaces.".into());
            }
        }
        for model in [&self.openrouter_text, &self.openrouter_vision] {
            if model != "openrouter/free" && !model.ends_with(":free") {
                return Err("OpenRouter models must be openrouter/free or end in :free.".into());
            }
        }
        if !matches!(
            self.whisper.as_str(),
            "whisper-large-v3-turbo" | "whisper-large-v3"
        ) {
            return Err("Select a supported Whisper model.".into());
        }
        if !matches!(self.language.as_str(), "en" | "auto")
            && self.language != current.speech_language
        {
            return Err("Select English or automatic language detection.".into());
        }
        if !(350..=2000).contains(&self.silence_ms) {
            return Err("Silence duration must be between 350 and 2000 ms.".into());
        }
        if !(1..=24).contains(&self.max_turns) {
            return Err("Agent turn limit must be between 1 and 24.".into());
        }
        let mut next = current.clone();
        next.apply_provider_preset(self.provider);
        next.text_model = self.groq_text;
        next.vision_model = self.groq_vision;
        next.openrouter_text_model = self.openrouter_text;
        next.openrouter_vision_model = self.openrouter_vision;
        next.whisper_model = self.whisper;
        next.auto_failover = self.failover;
        if next.speech_language != self.language {
            next.reply_language = if self.language == "en" {
                "English"
            } else {
                "user's language"
            }
            .into();
            next.speech_language = self.language;
        }
        next.vad_silence_ms = self.silence_ms;
        next.max_turns = self.max_turns;
        next.tts_enabled = self.spoken_replies;
        next.voice_barge_in = self.barge_in;
        next.start_notch_only = self.start_notch_only;
        next.confirm_destructive = self.confirm_destructive;
        Ok(next)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn applies_settings_without_replacing_stored_keys() {
        let config = AiConfig {
            groq_key_dpapi_b64: "stored-groq".into(),
            openrouter_key_dpapi_b64: "stored-openrouter".into(),
            ..Default::default()
        };
        let mut settings = PanelSettings::from(&config);
        settings.provider = ProviderPreset::OpenRouter;
        settings.silence_ms = 900;
        settings.start_notch_only = true;
        settings.spoken_replies = false;
        let next = settings.apply(&config).unwrap();
        assert_eq!(next.groq_key_dpapi_b64, config.groq_key_dpapi_b64);
        assert_eq!(
            next.openrouter_key_dpapi_b64,
            config.openrouter_key_dpapi_b64
        );
        assert_eq!(next.vad_silence_ms, 900);
        assert!(next.start_notch_only);
        assert!(!next.tts_enabled);
        assert_eq!(next.provider, ProviderPreset::OpenRouter);
    }

    #[test]
    fn rejects_out_of_range_settings_and_paid_openrouter_models() {
        let config = AiConfig::default();
        let mut settings = PanelSettings::from(&config);
        settings.silence_ms = 20;
        assert!(settings.apply(&config).is_err());
        let mut settings = PanelSettings::from(&config);
        settings.openrouter_text = "provider/paid-model".into();
        assert!(settings.apply(&config).is_err());
    }

    #[test]
    fn new_preferences_round_trip_and_old_config_uses_defaults() {
        let legacy: AiConfig = serde_json::from_str("{}").unwrap();
        assert!(legacy.tts_enabled);
        assert!(!legacy.voice_barge_in);
        assert!(!legacy.start_notch_only);

        let mut settings = PanelSettings::from(&legacy);
        settings.spoken_replies = false;
        settings.barge_in = true;
        settings.start_notch_only = true;
        let updated = settings.apply(&legacy).unwrap();
        let saved = serde_json::to_string(&updated).unwrap();
        let restored: AiConfig = serde_json::from_str(&saved).unwrap();
        assert!(!restored.tts_enabled);
        assert!(restored.voice_barge_in);
        assert!(restored.start_notch_only);
    }
}
