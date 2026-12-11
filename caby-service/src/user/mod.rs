use std::path::PathBuf;

use anyhow::anyhow;
use argon2::{Argon2, PasswordHasher, PasswordVerifier};
use serde::{Deserialize, Serialize};
use tokio::fs::{self, try_exists, write};

use crate::{auth::Token, user::user_store::PASSWORD_FILE, Result};

pub mod user_name_generator;
pub mod user_store;

pub enum UserType {
    Person,
    Agent,
}

#[derive(Serialize, Deserialize, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash, Debug)]
#[serde(rename_all = "snake_case")]
pub enum Permission {
    View,
    Download,
    Write,
    Delete,
}

impl TryFrom<&str> for Permission {
    type Error = crate::Error;

    fn try_from(value: &str) -> Result<Self> {
        match value {
            "view" => Ok(Self::View),
            "download" => Ok(Self::Download),
            "write" => Ok(Self::Write),
            "delete" => Ok(Self::Delete),
            _ => Err(anyhow!("unknown permission '{}'", value)),
        }
    }
}

impl From<Permission> for &'static str {
    fn from(permission: Permission) -> Self {
        match permission {
            Permission::View => "view",
            Permission::Download => "download",
            Permission::Write => "write",
            Permission::Delete => "delete",
        }
    }
}

#[derive(Clone)]
pub struct SpaceAccess {
    pub name: String,
    // todo: action:path grant strings (e.g. "view:*", "*:*", "write:/some/path"); model undesigned
    pub permissions: Vec<String>,
}

#[derive(Clone)]
pub struct Account {
    // config values
    pub name: String,
    pub key: String,
    pub id: Option<String>,
    pub path: PathBuf,
    pub email: Option<String>,
    pub activation_token: Option<String>,
    pub space_access: Vec<SpaceAccess>,
    // todo: profile
    // pub user_type: UserType,
}

pub fn try_hash_password(password: &str) -> Result<String> {
    let argon2 = Argon2::default();
    argon2
        .hash_password(password.as_bytes())
        .map_err(|err| anyhow!("could not hash password: {}", err))
        .map(|p| p.to_string())
}

impl Account {
    // If the user's directory exists and has a `password` file then the user is activated
    pub async fn is_activated(&self) -> Result<bool> {
        let user_dir_exists = match try_exists(&self.path).await {
            Ok(e) => e,
            Err(err) => {
                return Err(anyhow!("could not lookup user dir: {}", err));
            }
        };

        if (!user_dir_exists) {
            return Ok(false);
        }

        let password_exists = match try_exists(&self.path.join(PASSWORD_FILE)).await {
            Ok(e) => e,
            Err(err) => {
                return Err(anyhow!(
                    "could not lookup activation_attempts file in user dir: {}",
                    err
                ));
            }
        };

        if (!password_exists) {
            return Ok(false);
        }

        Ok(true)
    }

    pub async fn is_password(&self, password: &str) -> Result<bool> {
        let hash = fs::read_to_string(self.path.join(PASSWORD_FILE))
            .await
            .map_err(|err| anyhow!("could not read password file: {}", err))?;

        let parsed_hash = argon2::PasswordHash::new(&hash)
            .map_err(|err| anyhow!("could not parse password hash: {}", err))?;

        Ok(Argon2::default()
            .verify_password(password.as_bytes(), &parsed_hash)
            .is_ok())
    }

    // todo: this should accept more args in the future for things like level of access and lifetime
    pub async fn create_session(&self) -> Result<Token> {
        let token = Token::new()?;

        // write the session file
        write(
            self.path.join(format!("session_{}", token.value)),
            token.to_file_string(),
        )
        .await
        .map_err(|err| anyhow!(err).context("could not write session file"))?;

        Ok(token)
    }
}
