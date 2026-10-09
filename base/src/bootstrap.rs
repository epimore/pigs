use crate::serde::Deserialize;
use exception::{GlobalError, GlobalResult};
use std::net::IpAddr;

/// Initial administrator configuration shared by applications.
/// Only the password source is consumed once; the login restriction remains active.
/// Persistence, password policy, roles and initialization transactions belong to the caller.
#[derive(Clone, Deserialize)]
pub struct AdminCredentials {
    #[serde(default = "default_username")]
    pub username: String,
    #[serde(default)]
    pub pass_crypto_enable: bool,
    #[serde(default)]
    pub pass: String,
    #[serde(default = "default_local_login_only")]
    pub local_login_only: bool,
}

impl Default for AdminCredentials {
    fn default() -> Self {
        Self {
            username: default_username(),
            pass_crypto_enable: false,
            pass: String::new(),
            local_login_only: default_local_login_only(),
        }
    }
}

impl AdminCredentials {
    pub fn validate(&self) -> GlobalResult<()> {
        if self.username.trim().is_empty() {
            return Err(GlobalError::new_sys_error(
                "bootstrap administrator username is required",
                |_| {},
            ));
        }
        Ok(())
    }

    /// Read the password only after the caller has established that initialization is needed.
    pub fn password(&self) -> GlobalResult<String> {
        if self.pass.is_empty() {
            return Err(GlobalError::new_sys_error(
                "bootstrap administrator password is required",
                |_| {},
            ));
        }
        if self.pass_crypto_enable {
            crate::utils::crypto::default_decrypt(&self.pass)
        } else {
            Ok(self.pass.clone())
        }
    }
}

/// Apply the bootstrap account's restriction to the actual transport peer.
/// Callers must normalize account names according to their own identity rules.
/// Proxy headers are not transport identity.
pub fn local_admin_login_allowed(
    admin_username: Option<&str>,
    local_login_only: bool,
    username: &str,
    remote_ip: Option<IpAddr>,
) -> bool {
    !local_login_only
        || admin_username != Some(username)
        || remote_ip.is_some_and(|ip| ip.is_loopback())
}

fn default_local_login_only() -> bool {
    true
}

fn default_username() -> String {
    "admin".to_string()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn bootstrap_defaults_allow_password_to_be_removed_after_initialization() {
        let config: AdminCredentials = crate::serde_yaml::from_str("{}").unwrap();
        assert_eq!(config.username, "admin");
        assert!(config.local_login_only);
        config.validate().unwrap();
        assert!(config.password().is_err());
    }

    #[test]
    fn bootstrap_plaintext_and_encrypted_password_sources() {
        let password = "bootstrap-test-password";
        for encrypted in [false, true] {
            let config = AdminCredentials {
                pass_crypto_enable: encrypted,
                pass: if encrypted {
                    crate::utils::crypto::default_encrypt(password).unwrap()
                } else {
                    password.into()
                },
                ..Default::default()
            };
            assert_eq!(config.password().unwrap(), password);
        }
    }

    #[test]
    fn bootstrap_local_login_policy_matches_transport_identity() {
        let local_v4 = Some("127.0.0.1".parse().unwrap());
        let local_v6 = Some("::1".parse().unwrap());
        let remote = Some("192.0.2.10".parse().unwrap());
        assert!(local_admin_login_allowed(
            Some("admin"),
            true,
            "admin",
            local_v4
        ));
        assert!(local_admin_login_allowed(
            Some("admin"),
            true,
            "admin",
            local_v6
        ));
        assert!(!local_admin_login_allowed(
            Some("admin"),
            true,
            "admin",
            remote
        ));
        assert!(!local_admin_login_allowed(
            Some("admin"),
            true,
            "admin",
            None
        ));
        assert!(local_admin_login_allowed(
            Some("admin"),
            true,
            "other-user",
            remote
        ));
        assert!(local_admin_login_allowed(
            Some("admin"),
            false,
            "admin",
            remote
        ));
        assert!(local_admin_login_allowed(None, true, "admin", None));
        let config: AdminCredentials =
            crate::serde_yaml::from_str("local_login_only: false").unwrap();
        assert!(!config.local_login_only);
    }

    #[test]
    fn bootstrap_invalid_inputs_return_errors_without_credentials() {
        let config = AdminCredentials {
            username: " ".into(),
            ..Default::default()
        };
        assert!(config.validate().is_err());
        let config = AdminCredentials {
            pass_crypto_enable: true,
            pass: "AA==".into(),
            ..Default::default()
        };
        let error = config.password().unwrap_err();
        assert!(!error.to_string().contains(&config.pass));
    }
}
