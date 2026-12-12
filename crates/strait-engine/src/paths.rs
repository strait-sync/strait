// SPDX-FileCopyrightText: The Strait contributors
// SPDX-License-Identifier: AGPL-3.0-or-later

//! Where the configuration file and the data directory are (CLI-2).

use std::path::PathBuf;

/// The environment the paths depend on, so they can be computed without touching it.
#[derive(Debug, Clone, Default)]
pub struct Environment {
    pub strait_config: Option<PathBuf>,
    pub xdg_config_home: Option<PathBuf>,
    pub xdg_state_home: Option<PathBuf>,
    pub home: Option<PathBuf>,
}

impl Environment {
    /// The process's own environment.
    pub fn current() -> Self {
        let path = |name: &str| {
            std::env::var_os(name)
                .filter(|value| !value.is_empty())
                .map(PathBuf::from)
        };
        Environment {
            strait_config: path("STRAIT_CONFIG"),
            xdg_config_home: path("XDG_CONFIG_HOME"),
            xdg_state_home: path("XDG_STATE_HOME"),
            home: path("HOME"),
        }
    }

    /// `--config`, else `$STRAIT_CONFIG`, else `$XDG_CONFIG_HOME/strait/strait.toml`.
    pub fn config_file(&self, flag: Option<PathBuf>) -> Option<PathBuf> {
        flag.or_else(|| self.strait_config.clone()).or_else(|| {
            self.xdg_config_home
                .clone()
                .or_else(|| self.home.as_ref().map(|home| home.join(".config")))
                .map(|base| base.join("strait").join("strait.toml"))
        })
    }

    /// `--data-dir`, else `$XDG_STATE_HOME/strait`.
    pub fn data_dir(&self, flag: Option<PathBuf>) -> Option<PathBuf> {
        flag.or_else(|| {
            self.xdg_state_home
                .clone()
                .or_else(|| {
                    self.home
                        .as_ref()
                        .map(|home| home.join(".local").join("state"))
                })
                .map(|base| base.join("strait"))
        })
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn environment() -> Environment {
        Environment {
            strait_config: None,
            xdg_config_home: Some("/xdg/config".into()),
            xdg_state_home: Some("/xdg/state".into()),
            home: Some("/home/me".into()),
        }
    }

    #[test]
    fn the_flag_wins_then_the_variable_then_xdg() {
        let mut env = environment();
        assert_eq!(
            env.config_file(None).unwrap(),
            PathBuf::from("/xdg/config/strait/strait.toml")
        );
        env.strait_config = Some("/etc/s.toml".into());
        assert_eq!(env.config_file(None).unwrap(), PathBuf::from("/etc/s.toml"));
        assert_eq!(
            env.config_file(Some("/flag.toml".into())).unwrap(),
            PathBuf::from("/flag.toml")
        );
    }

    #[test]
    fn xdg_falls_back_to_home() {
        let env = Environment {
            home: Some("/home/me".into()),
            ..Default::default()
        };
        assert_eq!(
            env.config_file(None).unwrap(),
            PathBuf::from("/home/me/.config/strait/strait.toml")
        );
        assert_eq!(
            env.data_dir(None).unwrap(),
            PathBuf::from("/home/me/.local/state/strait")
        );
    }

    #[test]
    fn the_data_dir_flag_wins() {
        assert_eq!(
            environment().data_dir(Some("/data".into())).unwrap(),
            PathBuf::from("/data")
        );
        assert_eq!(
            environment().data_dir(None).unwrap(),
            PathBuf::from("/xdg/state/strait")
        );
    }
}
