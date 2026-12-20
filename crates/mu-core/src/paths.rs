use crate::error::CoreError;
use std::path::PathBuf;

pub const APP_DIR_NAME: &str = "mu-harness";

pub fn config_dir() -> Result<PathBuf, CoreError> {
    if let Ok(xdg) = std::env::var("XDG_CONFIG_HOME")
        && !xdg.trim().is_empty()
    {
        return Ok(PathBuf::from(xdg).join(APP_DIR_NAME));
    }
    let home = std::env::var("HOME")
        .map_err(|_| CoreError::Io("HOME environment variable is not set".to_string()))?;
    Ok(PathBuf::from(home).join(".config").join(APP_DIR_NAME))
}

pub fn data_dir() -> Result<PathBuf, CoreError> {
    if let Ok(xdg) = std::env::var("XDG_DATA_HOME")
        && !xdg.trim().is_empty()
    {
        return Ok(PathBuf::from(xdg).join(APP_DIR_NAME));
    }
    let home = std::env::var("HOME")
        .map_err(|_| CoreError::Io("HOME environment variable is not set".to_string()))?;
    Ok(PathBuf::from(home)
        .join(".local")
        .join("share")
        .join(APP_DIR_NAME))
}

pub fn config_file_path() -> Result<PathBuf, CoreError> {
    Ok(config_dir()?.join("config.toml"))
}

pub fn auth_file_path() -> Result<PathBuf, CoreError> {
    Ok(config_dir()?.join("auth.json"))
}

pub fn sessions_dir() -> Result<PathBuf, CoreError> {
    Ok(data_dir()?.join("sessions"))
}

pub fn history_file_path() -> Result<PathBuf, CoreError> {
    Ok(data_dir()?.join("history.jsonl"))
}

pub fn cache_dir() -> Result<PathBuf, CoreError> {
    if let Ok(xdg) = std::env::var("XDG_CACHE_HOME")
        && !xdg.trim().is_empty()
    {
        return Ok(PathBuf::from(xdg).join(APP_DIR_NAME));
    }
    let home = std::env::var("HOME")
        .map_err(|_| CoreError::Io("HOME environment variable is not set".to_string()))?;
    Ok(PathBuf::from(home).join(".cache").join(APP_DIR_NAME))
}

pub fn models_cache_path() -> Result<PathBuf, CoreError> {
    Ok(cache_dir()?.join("models-cache.json"))
}
