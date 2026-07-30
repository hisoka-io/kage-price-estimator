use std::net::SocketAddr;

use serde::Deserialize;

/// Pricing service configuration. Loaded from an optional JSON file (path in
/// `KAGE_PRICING_CONFIG`), then overridden field-by-field from
/// `KAGE_PRICING_*` env vars.
#[derive(Debug, Deserialize)]
#[serde(deny_unknown_fields, default)]
pub struct Config {
    pub listen_addr: SocketAddr,
}

impl Default for Config {
    fn default() -> Self {
        Self {
            listen_addr: SocketAddr::from(([127, 0, 0, 1], 8081)),
        }
    }
}

#[derive(Debug, thiserror::Error)]
pub enum ConfigError {
    #[error("reading config file {path}: {source}")]
    Read {
        path: String,
        source: std::io::Error,
    },
    #[error("parsing config file {path}: {source}")]
    Parse {
        path: String,
        source: serde_json::Error,
    },
    #[error("invalid env var {key}: {reason}")]
    Env { key: String, reason: String },
}

impl Config {
    pub fn load() -> Result<Self, ConfigError> {
        let file = match std::env::var("KAGE_PRICING_CONFIG") {
            Ok(path) => {
                let contents =
                    std::fs::read_to_string(&path).map_err(|source| ConfigError::Read {
                        path: path.clone(),
                        source,
                    })?;
                Some((path, contents))
            }
            Err(_) => None,
        };
        Self::load_from(file, |key| std::env::var(key).ok())
    }

    /// Env vars beat the file; the file beats defaults. Separated from
    /// `load` so precedence is testable without touching process env.
    fn load_from(
        file: Option<(String, String)>,
        env: impl Fn(&str) -> Option<String>,
    ) -> Result<Self, ConfigError> {
        let mut cfg = match file {
            Some((path, contents)) => serde_json::from_str(&contents)
                .map_err(|source| ConfigError::Parse { path, source })?,
            None => Self::default(),
        };
        if let Some(v) = env("KAGE_PRICING_LISTEN_ADDR") {
            cfg.listen_addr = v.parse().map_err(|e| ConfigError::Env {
                key: "KAGE_PRICING_LISTEN_ADDR".into(),
                reason: format!("{e}: {v:?}"),
            })?;
        }
        Ok(cfg)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn no_env(_: &str) -> Option<String> {
        None
    }

    #[test]
    fn defaults_when_nothing_set() {
        let cfg = Config::load_from(None, no_env).unwrap();
        assert_eq!(cfg.listen_addr, "127.0.0.1:8081".parse().unwrap());
    }

    #[test]
    fn file_beats_defaults_env_beats_file() {
        let file = Some((
            "test.json".into(),
            r#"{"listen_addr": "0.0.0.0:9000"}"#.into(),
        ));
        let cfg = Config::load_from(file.clone(), no_env).unwrap();
        assert_eq!(cfg.listen_addr, "0.0.0.0:9000".parse().unwrap());

        let cfg = Config::load_from(file, |k| {
            (k == "KAGE_PRICING_LISTEN_ADDR").then(|| "127.0.0.1:7777".into())
        })
        .unwrap();
        assert_eq!(cfg.listen_addr, "127.0.0.1:7777".parse().unwrap());
    }

    #[test]
    fn unknown_file_key_and_bad_env_are_errors() {
        let file = Some(("test.json".into(), r#"{"nope": 1}"#.into()));
        assert!(matches!(
            Config::load_from(file, no_env),
            Err(ConfigError::Parse { .. })
        ));
        assert!(matches!(
            Config::load_from(None, |_| Some("not-an-addr".into())),
            Err(ConfigError::Env { .. })
        ));
    }
}
