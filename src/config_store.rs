use std::fs;
use std::io;
use std::path::{Path, PathBuf};

use pixelvoice_core::{AppConfig, SttBackend};

pub const DEFAULT_WHISPER_MODEL_FILE: &str = "ggml-base.en.bin";
pub const DEFAULT_WHISPER_MODEL_URL: &str =
    "https://huggingface.co/ggerganov/whisper.cpp/resolve/main/ggml-base.en.bin";

pub fn config_dir() -> PathBuf {
    if let Ok(xdg) = std::env::var("XDG_CONFIG_HOME") {
        if !xdg.trim().is_empty() {
            return PathBuf::from(xdg).join("pixelvoice");
        }
    }
    if let Ok(home) = std::env::var("HOME") {
        return PathBuf::from(home).join(".config").join("pixelvoice");
    }
    PathBuf::from(".")
}

pub fn models_dir() -> PathBuf {
    config_dir().join("models")
}

pub fn default_whisper_model_path() -> PathBuf {
    models_dir().join(DEFAULT_WHISPER_MODEL_FILE)
}

pub fn config_path() -> PathBuf {
    config_dir().join("config.json")
}

pub fn load_or_create_config() -> AppConfig {
    let path = config_path();
    let mut cfg = if let Ok(raw) = fs::read_to_string(&path) {
        AppConfig::from_json_or_default(&raw).unwrap_or_default()
    } else {
        let mut default = AppConfig::default();
        default.whisper_model_path = default_whisper_model_path().to_string_lossy().into_owned();
        let _ = save_config(&default);
        default
    };

    if cfg.whisper_model_path.trim().is_empty() {
        cfg.whisper_model_path = default_whisper_model_path().to_string_lossy().into_owned();
    }

    if cfg.api_key.trim().is_empty() {
        if let Ok(key) = std::env::var("GEMINI_API_KEY") {
            if !key.trim().is_empty() {
                cfg.api_key = key;
            }
        } else if let Ok(key) = std::env::var("OPENAI_API_KEY") {
            if !key.trim().is_empty() {
                cfg.api_key = key;
            }
        }
    }

    if cfg.backend == SttBackend::Gemini
        && cfg.api_key.trim().is_empty()
        && Path::new(cfg.whisper_model_path.trim()).is_file()
    {
        cfg.backend = SttBackend::LocalWhisper;
    }

    cfg
}

pub fn save_config(cfg: &AppConfig) -> io::Result<()> {
    let dir = config_dir();
    fs::create_dir_all(&dir)?;
    let pretty = serde_json::to_string_pretty(cfg)
        .map_err(|e| io::Error::new(io::ErrorKind::InvalidData, e))?;
    fs::write(config_path(), pretty)
}

pub fn download_default_whisper_model() -> Result<PathBuf, String> {
    let dest = default_whisper_model_path();
    if let Some(parent) = dest.parent() {
        fs::create_dir_all(parent).map_err(|e| e.to_string())?;
    }
    let tmp = dest.with_extension("bin.part");

    let resp = ureq::get(DEFAULT_WHISPER_MODEL_URL)
        .call()
        .map_err(|e| format!("download failed: {e}"))?;
    let mut reader = resp.into_reader();
    let mut file = fs::File::create(&tmp).map_err(|e| e.to_string())?;
    io::copy(&mut reader, &mut file).map_err(|e| e.to_string())?;
    fs::rename(&tmp, &dest).map_err(|e| e.to_string())?;
    Ok(dest)
}
