use std::{
    io::ErrorKind,
    path::{Path, PathBuf},
};

use anyhow::Context;
use jiff::Timestamp;
use serde::{de::DeserializeOwned, Deserialize, Serialize};
use tokio::{
    fs::{self, OpenOptions},
    io::AsyncWriteExt,
};
use tracing::warn;

use crate::{
    config::{ManagedBy, UserConfig},
    validation::{exec_stack, prefabs::username_validation},
    Result,
};

pub type OidcKey = (String, String);

pub const ACCOUNT_FILE: &str = "account.json";
pub const OIDC_FILE: &str = "oidc.json";
pub const PASSWORD_FILE: &str = "password";

#[derive(Serialize, Deserialize, Clone)]
pub struct AccountFile {
    pub id: String,
    pub created_at: Timestamp,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub username: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub email: Option<String>,
}

impl AccountFile {
    pub fn new(username: Option<String>, email: Option<String>) -> Self {
        AccountFile {
            id: xid::new().to_string(),
            created_at: Timestamp::now(),
            username,
            email,
        }
    }
}

#[derive(Serialize, Deserialize, Clone)]
pub struct OidcIdentity {
    pub issuer: String,
    pub subject: String,
    pub linked_at: Timestamp,
}

#[derive(Serialize, Deserialize, Clone, Default)]
pub struct OidcFile {
    pub identities: Vec<OidcIdentity>,
}

pub struct AccountDir {
    pub key: String,
    pub path: PathBuf,
    pub account: Option<AccountFile>,
    pub oidc: Option<OidcFile>,
}

impl AccountDir {
    pub fn into_app_user(self) -> Option<(UserConfig, Vec<OidcKey>)> {
        let oidc = self.oidc?;
        let identities = oidc
            .identities
            .into_iter()
            .map(|i| (i.issuer, i.subject))
            .collect();
        let name = self
            .account
            .as_ref()
            .and_then(|a| a.username.clone())
            .filter(|username| username.to_lowercase() == self.key)
            .unwrap_or(self.key);
        let user = UserConfig {
            name,
            path: self.path,
            email: self.account.as_ref().and_then(|a| a.email.clone()),
            activation_token: None,
            spaces: vec![],
            managed_by: ManagedBy::App,
            id: self.account.map(|a| a.id),
        };
        Some((user, identities))
    }
}

async fn try_read_json<T: DeserializeOwned>(path: &Path) -> Result<Option<T>> {
    let content = match fs::read_to_string(path).await {
        Ok(c) => c,
        Err(err) if err.kind() == ErrorKind::NotFound => return Ok(None),
        Err(err) => {
            return Err(anyhow::Error::from(err).context(format!("could not read {:?}", path)))
        }
    };
    let parsed =
        serde_json::from_str(&content).with_context(|| format!("could not parse {:?}", path))?;
    Ok(Some(parsed))
}

pub async fn try_create_account_dir(users_path: &Path, username: &str) -> Result<Option<PathBuf>> {
    let path = users_path.join(username.to_lowercase());
    match fs::create_dir(&path).await {
        Ok(()) => Ok(Some(path)),
        Err(err) if err.kind() == ErrorKind::AlreadyExists => Ok(None),
        Err(err) => {
            Err(anyhow::Error::from(err)
                .context(format!("could not create user directory {:?}", path)))
        }
    }
}

pub async fn try_read_account(dir: &Path) -> Result<Option<AccountFile>> {
    try_read_json(&dir.join(ACCOUNT_FILE)).await
}

pub async fn try_write_account(dir: &Path, account: &AccountFile) -> Result<()> {
    let path = dir.join(ACCOUNT_FILE);
    let serialized =
        serde_json::to_string_pretty(account).context("could not serialize account file")?;
    let mut file = OpenOptions::new()
        .write(true)
        .create_new(true)
        .open(&path)
        .await
        .with_context(|| format!("could not create account file {:?}", path))?;
    file.write_all(serialized.as_bytes())
        .await
        .with_context(|| format!("could not write account file {:?}", path))?;
    Ok(())
}

pub async fn try_read_oidc(dir: &Path) -> Result<Option<OidcFile>> {
    try_read_json(&dir.join(OIDC_FILE)).await
}

pub async fn try_write_oidc(dir: &Path, oidc: &OidcFile) -> Result<()> {
    let path = dir.join(OIDC_FILE);
    let serialized = serde_json::to_string_pretty(oidc).context("could not serialize OIDC file")?;
    fs::write(&path, serialized)
        .await
        .with_context(|| format!("could not write OIDC file {:?}", path))?;
    Ok(())
}

async fn is_activated_dir(dir: &Path, oidc: &Option<OidcFile>) -> bool {
    oidc.is_some()
        || fs::try_exists(dir.join(PASSWORD_FILE))
            .await
            .unwrap_or(false)
}

async fn try_load_account_dir(path: PathBuf, key: String) -> Result<AccountDir> {
    let oidc = try_read_oidc(&path).await?;
    let mut account = try_read_account(&path).await?;

    if account.is_none() && is_activated_dir(&path, &oidc).await {
        let backfilled = AccountFile::new(None, None);
        match try_write_account(&path, &backfilled).await {
            Ok(()) => account = Some(backfilled),
            Err(err) => warn!("could not backfill account file for user {}: {}", key, err),
        }
    }

    Ok(AccountDir {
        key,
        path,
        account,
        oidc,
    })
}

pub async fn try_load_account_dirs(users_path: &Path) -> Result<Vec<AccountDir>> {
    let mut entries = fs::read_dir(users_path)
        .await
        .with_context(|| format!("could not read users path at {:?}", users_path))?;

    let mut out = Vec::new();
    while let Some(entry) = entries
        .next_entry()
        .await
        .with_context(|| format!("could not read users path at {:?}", users_path))?
    {
        let is_dir = entry.file_type().await.map(|t| t.is_dir()).unwrap_or(false);
        if !is_dir {
            continue;
        }

        let Some(name) = entry.file_name().to_str().map(str::to_owned) else {
            warn!(
                "skipping user directory with a non-UTF-8 name: {:?}",
                entry.path()
            );
            continue;
        };
        let rules = username_validation();
        if let Some(errs) = exec_stack(&rules, name.as_str()) {
            warn!("skipping user directory {:?}: {}", name, errs);
            continue;
        }
        if name != name.to_lowercase() {
            warn!(
                "skipping user directory {:?}: user directories must be lowercase",
                name
            );
            continue;
        }

        match try_load_account_dir(entry.path(), name.clone()).await {
            Ok(dir) => out.push(dir),
            Err(err) => warn!("skipping user directory {:?}: {}", name, err),
        }
    }

    Ok(out)
}

#[cfg(test)]
mod tests {
    use super::*;

    async fn temp_users() -> PathBuf {
        let path = std::env::temp_dir().join(format!("caby-users-{}", xid::new()));
        fs::create_dir_all(&path).await.unwrap();
        path
    }

    fn identity(subject: &str) -> OidcIdentity {
        OidcIdentity {
            issuer: "https://id.rocinante.test".to_owned(),
            subject: subject.to_owned(),
            linked_at: Timestamp::now(),
        }
    }

    fn find<'a>(dirs: &'a [AccountDir], key: &str) -> Option<&'a AccountDir> {
        dirs.iter().find(|d| d.key == key)
    }

    #[tokio::test]
    async fn create_account_dir_refuses_existing_name_ignoring_case() {
        let users = temp_users().await;

        let created = try_create_account_dir(&users, "Holden")
            .await
            .unwrap()
            .unwrap();
        assert_eq!(created, users.join("holden"));
        assert!(try_create_account_dir(&users, "holden")
            .await
            .unwrap()
            .is_none());
    }

    #[tokio::test]
    async fn write_account_never_overwrites_an_id() {
        let users = temp_users().await;
        let dir = try_create_account_dir(&users, "naomi")
            .await
            .unwrap()
            .unwrap();
        let first = AccountFile::new(
            Some("Naomi".to_owned()),
            Some("naomi@rocinante.test".to_owned()),
        );

        try_write_account(&dir, &first).await.unwrap();
        assert!(try_write_account(&dir, &AccountFile::new(None, None))
            .await
            .is_err());

        let stored = try_read_account(&dir).await.unwrap().unwrap();
        assert_eq!(stored.id, first.id);
        assert_eq!(stored.username.as_deref(), Some("Naomi"));
        assert_eq!(stored.email.as_deref(), Some("naomi@rocinante.test"));
    }

    #[tokio::test]
    async fn load_backfills_account_for_activated_dirs_only() {
        let users = temp_users().await;
        let holden = try_create_account_dir(&users, "Holden")
            .await
            .unwrap()
            .unwrap();
        fs::write(holden.join(PASSWORD_FILE), "hash").await.unwrap();
        let naomi = try_create_account_dir(&users, "naomi")
            .await
            .unwrap()
            .unwrap();
        try_write_oidc(
            &naomi,
            &OidcFile {
                identities: vec![identity("naomi-sub")],
            },
        )
        .await
        .unwrap();
        try_create_account_dir(&users, "amos")
            .await
            .unwrap()
            .unwrap();

        let dirs = try_load_account_dirs(&users).await.unwrap();

        assert!(find(&dirs, "holden").unwrap().account.is_some());
        assert!(try_read_account(&holden).await.unwrap().is_some());
        let naomi_dir = find(&dirs, "naomi").unwrap();
        assert!(naomi_dir.account.is_some());
        assert_eq!(
            naomi_dir.oidc.as_ref().unwrap().identities[0].subject,
            "naomi-sub"
        );
        assert!(find(&dirs, "amos").unwrap().account.is_none());
    }

    #[tokio::test]
    async fn load_skips_invalid_names_uppercase_dirs_and_old_oidc_files() {
        let users = temp_users().await;
        fs::create_dir(users.join(".marco")).await.unwrap();
        fs::create_dir(users.join("Amos")).await.unwrap();
        let old = try_create_account_dir(&users, "a1b2c3")
            .await
            .unwrap()
            .unwrap();
        fs::write(
            old.join(OIDC_FILE),
            r#"{"issuer":"i","subject":"a1b2c3","email":null,"created_at":"x"}"#,
        )
        .await
        .unwrap();
        try_create_account_dir(&users, "holden")
            .await
            .unwrap()
            .unwrap();

        let dirs = try_load_account_dirs(&users).await.unwrap();

        assert_eq!(dirs.len(), 1);
        assert_eq!(dirs[0].key, "holden");
    }
}
