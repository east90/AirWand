use serde::{Deserialize, Serialize};
use std::collections::BTreeMap;
use std::fs;
use std::path::PathBuf;

use crate::logger;

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq)]
pub struct ButtonAction {
    /// "key", "media", "app", "url", "voice", "app_switcher", "none"
    pub r#type: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub key: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub action: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub target: Option<String>,
    /// Optional friendly display name for custom apps (e.g. "微信", "豆包", "Spotify")
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub label: Option<String>,
}

impl ButtonAction {
    pub fn app_display_name(&self) -> String {
        if let Some(ref lbl) = self.label {
            let trimmed = lbl.trim();
            if !trimmed.is_empty() {
                return trimmed.to_string();
            }
        }
        if let Some(ref target) = self.target {
            if let Some(rest) = target.strip_prefix("shell:AppsFolder\\") {
                return rest
                    .split('!')
                    .next()
                    .unwrap_or(rest)
                    .split('_')
                    .next()
                    .unwrap_or(rest)
                    .to_string();
            }
            if let Some(stem) = std::path::Path::new(target)
                .file_stem()
                .and_then(|s| s.to_str())
            {
                if !stem.is_empty() {
                    return stem.to_string();
                }
            }
            return target.clone();
        }
        "自定义应用".into()
    }
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct BridgeConfig {
    /// Playback endpoint substring to stream decoded remote mic audio into (VB-Cable)
    pub audio_output_device: String,
    /// Recording endpoint substring to temporarily switch default Windows mic to while speaking
    pub virtual_mic_device: String,
    /// Linear audio gain multiplier
    pub audio_gain: f32,
    /// Temporarily switch Windows default recording mic to virtual_mic_device while voice key is held
    pub auto_switch_mic: bool,
    /// Tap-to-Talk hands-free mode (press once to start, press again to stop)
    #[serde(default)]
    pub tap_to_talk: bool,
    /// Voice dictation mode: "doubao_ctrl_win" | "win_h" | "alt_space" | "none"
    pub voice_mode: String,
    /// Button mapping table
    pub buttons: BTreeMap<String, ButtonAction>,
}

impl Default for BridgeConfig {
    fn default() -> Self {
        let mut buttons = BTreeMap::new();
        let key_act = |k: &str| ButtonAction {
            r#type: "key".into(),
            key: Some(k.into()),
            action: None,
            target: None,
            label: None,
        };
        let media_act = |a: &str| ButtonAction {
            r#type: "media".into(),
            key: None,
            action: Some(a.into()),
            target: None,
            label: None,
        };

        buttons.insert("up".into(), key_act("up"));
        buttons.insert("down".into(), key_act("down"));
        buttons.insert("left".into(), key_act("left"));
        buttons.insert("right".into(), key_act("right"));
        buttons.insert("ok".into(), key_act("return"));
        buttons.insert("back".into(), key_act("escape"));
        buttons.insert("home".into(), key_act("win"));
        buttons.insert("mute".into(), media_act("mute"));
        buttons.insert("volume_up".into(), media_act("volume_up"));
        buttons.insert("volume_down".into(), media_act("volume_down"));
        buttons.insert(
            "youtube".into(),
            ButtonAction {
                r#type: "url".into(),
                key: None,
                action: None,
                target: Some("https://gemini.google.com".into()),
                label: None,
            },
        );
        buttons.insert("netflix".into(), media_act("next"));
        buttons.insert("power".into(), ButtonAction {
            r#type: "none".into(),
            key: None,
            action: None,
            target: None,
            label: None,
        });
        buttons.insert("input".into(), ButtonAction {
            r#type: "app_switcher".into(),
            key: None,
            action: None,
            target: None,
            label: None,
        });

        Self {
            audio_output_device: "CABLE Input".into(),
            virtual_mic_device: "CABLE Output".into(),
            audio_gain: 1.25,
            auto_switch_mic: true,
            tap_to_talk: false,
            voice_mode: "win_h".into(),
            buttons,
        }
    }
}

impl BridgeConfig {
    pub fn file_path() -> PathBuf {
        logger::app_data_dir().join("config.json")
    }

    pub fn load_or_create() -> Self {
        let path = Self::file_path();
        if let Ok(text) = fs::read_to_string(&path) {
            if let Ok(cfg) = serde_json::from_str::<Self>(&text) {
                return cfg;
            }
        }
        let cfg = Self::default();
        cfg.save();
        cfg
    }

    pub fn save(&self) {
        let path = Self::file_path();
        if let Ok(json) = serde_json::to_string_pretty(self) {
            let _ = fs::write(path, json);
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn legacy_button_action_without_label_deserializes() {
        let json = r#"{"type":"app","target":"C:\\Apps\\WeChat.exe"}"#;
        let act: ButtonAction = serde_json::from_str(json).unwrap();
        assert_eq!(act.label, None);
        assert_eq!(act.app_display_name(), "WeChat");
    }

    #[test]
    fn uwp_app_display_name_uses_label_or_fallback() {
        let act = ButtonAction {
            r#type: "app".into(),
            key: None,
            action: None,
            target: Some(r"shell:AppsFolder\Microsoft.WindowsCalculator_8wekyb3d8bbwe!App".into()),
            label: Some("计算器".into()),
        };
        assert_eq!(act.app_display_name(), "计算器");
    }
}
