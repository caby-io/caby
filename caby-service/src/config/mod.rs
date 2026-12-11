use crate::{
    config::{
        auth::AuthConfig,
        config_file::{get_config_path, ConfigFile},
        img_thumbs::ImgThumbsConfig,
        urls::UrlsConfig,
        validate_config::is_valid_meta_filename,
    },
    space::Space,
    user::{user_store::AccountDir, Account, SpaceAccess},
    Result,
};
use anyhow::{anyhow, Context};
use arc_swap::ArcSwap;
use chacha20poly1305::{aead::Generate, Key};
use serde::Deserialize;
use std::{collections::HashMap, env::var, path::PathBuf, sync::Arc};
use tracing::warn;

pub mod auth;
mod config_file;
pub mod img_thumbs;
pub mod urls;
mod validate_config;

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum ManagedBy {
    Config,
    App,
}

#[derive(Clone, Deserialize)]
pub struct SpaceConfig {
    pub name: String,
    pub display: String,

    pub live: PathBuf,
    pub meta: PathBuf,
    pub uploads: PathBuf,

    pub managed: bool,
    pub readonly: bool,
}

impl From<&SpaceConfig> for Space {
    fn from(val: &SpaceConfig) -> Self {
        Space {
            name: val.name.clone(),
            display: val.display.clone(),
            live: val.live.clone(),
            meta: val.meta.clone(),
            uploads: val.uploads.clone(),
            managed: val.managed,
            readonly: val.readonly,
        }
    }
}

#[derive(Clone, Deserialize)]
pub struct UserSpaceConfig {
    name: String,
    permissions: Vec<String>,
}

impl From<&UserSpaceConfig> for SpaceAccess {
    fn from(val: &UserSpaceConfig) -> Self {
        SpaceAccess {
            name: val.name.clone(),
            permissions: val.permissions.clone(),
        }
    }
}

#[derive(Clone)]
pub struct UserConfig {
    pub name: String,
    pub path: PathBuf,
    pub email: Option<String>,
    pub activation_token: Option<String>,
    pub spaces: Vec<UserSpaceConfig>,
    pub managed_by: ManagedBy,
    pub id: Option<String>,
}

impl From<&UserConfig> for Account {
    fn from(val: &UserConfig) -> Self {
        Account {
            name: val.name.clone(),
            key: val.name.to_lowercase(),
            id: val.id.clone(),
            path: val.path.clone(),
            email: val.email.clone(),
            activation_token: val.activation_token.clone(),
            space_access: val.spaces.iter().map(|s| s.into()).collect(),
        }
    }
}

// config that can be hot reloaded
#[derive(Clone)]
pub struct Runtime {
    pub spaces: HashMap<String, SpaceConfig>,
    pub users: HashMap<String, UserConfig>,
    pub oidc_index: HashMap<(String, String), String>,
    // todo: roles
}

impl Runtime {
    fn is_config_managed_user(&self, key: &str) -> bool {
        self.users
            .get(key)
            .is_some_and(|u| u.managed_by == ManagedBy::Config)
    }
}

#[derive(Clone)]
pub struct Config {
    // system settings
    pub directory_meta_filename: String,
    pub home_path: PathBuf,
    pub users_path: PathBuf,
    pub spaces_path: PathBuf,
    pub shares_path: PathBuf,

    // secrets
    pub token_encryption_key: Key,

    // application settings
    pub urls: UrlsConfig,
    pub auth: AuthConfig,
    pub img_thumbs: ImgThumbsConfig,
    pub runtime: Arc<ArcSwap<Runtime>>,
}

impl Config {
    pub fn find_user(&self, name: &str) -> Option<UserConfig> {
        self.runtime.load().users.get(&name.to_lowercase()).cloned()
    }

    pub fn find_user_by_oidc(&self, issuer: &str, subject: &str) -> Option<UserConfig> {
        let cfg_rtm = self.runtime.load();
        let key = cfg_rtm
            .oidc_index
            .get(&(issuer.to_owned(), subject.to_owned()))?;
        cfg_rtm.users.get(key).cloned()
    }

    pub fn is_name_taken(&self, name: &str) -> bool {
        self.runtime.load().users.contains_key(&name.to_lowercase())
    }

    pub fn is_email_taken(&self, email: &str) -> bool {
        self.runtime.load().users.values().any(|u| {
            u.email
                .as_ref()
                .is_some_and(|existing| existing.eq_ignore_ascii_case(email))
        })
    }

    pub fn find_space(&self, name: &str) -> Option<Space> {
        self.runtime.load().spaces.get(name).map(Space::from)
    }

    pub fn try_upsert_app_user(
        &self,
        mut user: UserConfig,
        identities: Vec<(String, String)>,
    ) -> Result<()> {
        user.managed_by = ManagedBy::App;
        let key = user.name.to_lowercase();
        let prev = self.runtime.rcu(|r| {
            if r.is_config_managed_user(&key) {
                return Arc::clone(r);
            }
            let mut next = (**r).clone();
            next.users.insert(key.clone(), user.clone());
            for identity in &identities {
                next.oidc_index.insert(identity.clone(), key.clone());
            }
            Arc::new(next)
        });
        if prev.is_config_managed_user(&key) {
            return Err(anyhow!("user {} is managed by config", key));
        }
        Ok(())
    }

    pub fn try_set_user_id(&self, name: &str, id: String) -> Result<()> {
        let key = name.to_lowercase();
        let prev = self.runtime.rcu(|r| {
            let Some(user) = r.users.get(&key) else {
                return Arc::clone(r);
            };
            let mut next = (**r).clone();
            next.users.insert(
                key.clone(),
                UserConfig {
                    id: Some(id.clone()),
                    ..user.clone()
                },
            );
            Arc::new(next)
        });
        if !prev.users.contains_key(&key) {
            return Err(anyhow!("user {} does not exist", key));
        }
        Ok(())
    }

    pub fn load_account_dirs(&self, dirs: Vec<AccountDir>) {
        for dir in dirs {
            if let Some(user) = self.find_user(&dir.key) {
                if user.managed_by == ManagedBy::Config {
                    if dir.oidc.is_some() {
                        warn!(
                            "ignoring OIDC identities in user directory {:?}: {} is managed by config",
                            dir.key, user.name
                        );
                    }
                    if let Some(account) = dir.account {
                        if let Err(err) = self.try_set_user_id(&dir.key, account.id) {
                            warn!("could not attach id to user {}: {}", user.name, err);
                        }
                    }
                    continue;
                }
            }

            let key = dir.key.clone();
            if let Some((user, identities)) = dir.into_app_user() {
                if let Err(err) = self.try_upsert_app_user(user, identities) {
                    warn!("skipping OIDC user directory {:?}: {}", key, err);
                }
            }
        }
    }

    pub async fn new() -> Result<Self> {
        let mut builder = ConfigBuilder::new();
        let home_path = var("CABY_HOME_PATH").context("missing CABY_HOME_PATH")?;

        // Load minimal settings from env
        builder
            .try_set_dir_meta_filename(var("CABY_DIRECTORY_META_FILENAME").ok())?
            .try_set_home_path(Some(home_path))?
            .try_set_users_path(var("CABY_USERS_PATH").ok())?
            .try_set_spaces_path(var("CABY_SPACES_PATH").ok())?
            .try_set_shares_path(var("CABY_SHARES_PATH").ok())?;

        // Load from config
        let config_file = ConfigFile::new_from_path(get_config_path()?).await?;

        let urls = UrlsConfig::try_new(config_file.urls)?;
        builder.try_set_urls(Some(urls.clone()))?;

        let auth = AuthConfig::try_new(config_file.auth, &urls)?;
        builder.try_set_auth(Some(auth))?;

        let img_thumbs = ImgThumbsConfig::try_new(config_file.img_thumbs)?;
        builder.try_set_img_thumbs(Some(img_thumbs))?;

        let Some(spaces_path) = builder.spaces_path.clone() else {
            return Err(anyhow!("no valid spaces path from environment variables"));
        };
        builder.try_set_spaces(Some(
            config_file
                .spaces
                .into_iter()
                .map(|s| s.into_space_config(&spaces_path))
                .collect(),
        ))?;

        let Some(users_path) = builder.users_path.clone() else {
            return Err(anyhow!("no valid users path from environment variables"));
        };
        builder.try_set_users(Some(
            config_file
                .users
                .into_iter()
                .map(|u| u.into_user_config(&users_path))
                .collect(),
        ));

        // Load overrides from env
        // todo: load overrides from env

        builder.build()
    }
}

#[derive(Default)]
pub struct ConfigBuilder {
    directory_meta_filename: Option<String>,
    home_path: Option<PathBuf>,
    users_path: Option<PathBuf>,
    spaces_path: Option<PathBuf>,
    shares_path: Option<PathBuf>,
    urls: Option<UrlsConfig>,
    auth: Option<AuthConfig>,
    img_thumbs: Option<ImgThumbsConfig>,
    spaces: HashMap<String, SpaceConfig>,
    users: HashMap<String, UserConfig>,
}

impl ConfigBuilder {
    pub fn new() -> Self {
        Self::default()
    }

    // overrides the field if the value is set
    fn try_override<T>(field: &mut Option<T>, value: Option<T>) {
        if value.is_none() {
            return;
        }

        *field = value
    }

    pub fn try_set_dir_meta_filename(&mut self, filename: Option<String>) -> Result<&mut Self> {
        let Some(f) = filename else { return Ok(self) };
        is_valid_meta_filename(&f)?;
        self.directory_meta_filename = Some(f);
        Ok(self)
    }

    pub fn try_set_home_path(&mut self, path: Option<impl Into<PathBuf>>) -> Result<&mut Self> {
        let Some(p) = path else {
            return Ok(self);
        };
        let pb = p.into();
        self.home_path = Some(pb.clone());
        self.try_set_users_path(Some(pb.join("users")))?;
        self.try_set_spaces_path(Some(pb.join("spaces")))?;
        self.try_set_shares_path(Some(pb.join("shares")))?;
        Ok(self)
    }

    pub fn try_set_users_path(&mut self, path: Option<impl Into<PathBuf>>) -> Result<&mut Self> {
        let Some(p) = path else {
            return Ok(self);
        };
        self.users_path = Some(p.into());
        Ok(self)
    }

    pub fn try_set_spaces_path(&mut self, path: Option<impl Into<PathBuf>>) -> Result<&mut Self> {
        let Some(p) = path else {
            return Ok(self);
        };
        self.spaces_path = Some(p.into());
        Ok(self)
    }

    pub fn try_set_shares_path(&mut self, path: Option<impl Into<PathBuf>>) -> Result<&mut Self> {
        let Some(p) = path else {
            return Ok(self);
        };
        self.shares_path = Some(p.into());
        Ok(self)
    }

    pub fn try_set_urls(&mut self, urls: Option<UrlsConfig>) -> Result<&mut Self> {
        let Some(u) = urls else {
            return Ok(self);
        };
        self.urls = Some(u);
        Ok(self)
    }

    pub fn try_set_auth(&mut self, auth: Option<AuthConfig>) -> Result<&mut Self> {
        let Some(a) = auth else {
            return Ok(self);
        };
        self.auth = Some(a);
        Ok(self)
    }

    pub fn try_set_img_thumbs(&mut self, img_thumbs: Option<ImgThumbsConfig>) -> Result<&mut Self> {
        let Some(t) = img_thumbs else {
            return Ok(self);
        };
        self.img_thumbs = Some(t);
        Ok(self)
    }

    pub fn try_set_spaces(&mut self, spaces: Option<Vec<SpaceConfig>>) -> Result<&mut Self> {
        let Some(sv) = spaces else {
            return Ok(self);
        };
        for s in sv {
            self.spaces.insert(s.name.clone(), s);
        }
        Ok(self)
    }

    pub fn try_set_users(&mut self, users: Option<Vec<UserConfig>>) -> Result<&mut Self> {
        let Some(uv) = users else {
            return Ok(self);
        };
        uv.iter().for_each(|u| {
            self.users.insert(u.name.to_lowercase(), u.clone());
        });
        Ok(self)
    }

    pub fn build(self) -> Result<Config> {
        let runtime = Runtime {
            spaces: self.spaces,
            users: self.users,
            oidc_index: HashMap::new(),
        };

        Ok(Config {
            directory_meta_filename: self.directory_meta_filename.ok_or(anyhow!(
                "missing directory meta filename (CABY_DIRECTORY_META_FILENAME)"
            ))?,
            // todo: get from file
            token_encryption_key: Key::generate(),
            home_path: self.home_path.ok_or(anyhow!("missing home path"))?,
            users_path: self.users_path.ok_or(anyhow!("missing users path"))?,
            spaces_path: self.spaces_path.ok_or(anyhow!("missing spaces path"))?,
            shares_path: self.shares_path.ok_or(anyhow!("missing shares path"))?,
            urls: self.urls.ok_or(anyhow!("missing urls config"))?,
            auth: self.auth.ok_or(anyhow!("missing auth config"))?,
            img_thumbs: self.img_thumbs.unwrap_or_default(),
            runtime: Arc::new(ArcSwap::from_pointee(runtime)),
        })
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::config::config_file::ConfigFileUrls;

    fn user(name: &str, managed_by: ManagedBy) -> UserConfig {
        UserConfig {
            name: name.to_owned(),
            path: PathBuf::from("/caby/users").join(name),
            email: None,
            activation_token: None,
            spaces: vec![],
            managed_by,
            id: None,
        }
    }

    fn test_config(users: Vec<UserConfig>) -> Config {
        let urls = UrlsConfig::try_new(Some(ConfigFileUrls {
            backend: Some("http://localhost:8080".to_owned()),
            frontend: Some("http://localhost:5173".to_owned()),
        }))
        .unwrap();
        let auth = AuthConfig::try_new(None, &urls).unwrap();
        let mut builder = ConfigBuilder::new();
        builder
            .try_set_dir_meta_filename(Some(".cabydir".to_owned()))
            .unwrap()
            .try_set_home_path(Some("/caby"))
            .unwrap()
            .try_set_urls(Some(urls))
            .unwrap()
            .try_set_auth(Some(auth))
            .unwrap()
            .try_set_users(Some(users))
            .unwrap();
        builder.build().unwrap()
    }

    const ISSUER: &str = "https://id.rocinante.test";

    fn identity(subject: &str) -> (String, String) {
        (ISSUER.to_owned(), subject.to_owned())
    }

    #[test]
    fn app_write_rejects_config_managed_user() {
        let cfg = test_config(vec![user("Holden", ManagedBy::Config)]);
        let mut holden = user("holden", ManagedBy::App);
        holden.email = Some("holden@rocinante.test".to_owned());

        assert!(cfg
            .try_upsert_app_user(holden, vec![identity("holden-sub")])
            .is_err());

        let stored = cfg.find_user("holden").unwrap();
        assert_eq!(stored.managed_by, ManagedBy::Config);
        assert_eq!(stored.email, None);
        assert!(cfg.find_user_by_oidc(ISSUER, "holden-sub").is_none());
    }

    #[test]
    fn app_write_replaces_app_managed_user() {
        let cfg = test_config(vec![]);
        cfg.try_upsert_app_user(user("naomi", ManagedBy::App), vec![])
            .unwrap();
        let mut naomi = user("naomi", ManagedBy::App);
        naomi.email = Some("naomi@rocinante.test".to_owned());

        cfg.try_upsert_app_user(naomi, vec![]).unwrap();

        let stored = cfg.find_user("naomi").unwrap();
        assert_eq!(stored.email.as_deref(), Some("naomi@rocinante.test"));
    }

    #[test]
    fn app_write_inserts_new_user_as_app_managed() {
        let cfg = test_config(vec![]);

        cfg.try_upsert_app_user(user("amos", ManagedBy::Config), vec![])
            .unwrap();

        assert_eq!(cfg.find_user("amos").unwrap().managed_by, ManagedBy::App);
    }

    #[test]
    fn app_write_indexes_oidc_identities_by_lowercase_key() {
        let cfg = test_config(vec![]);

        cfg.try_upsert_app_user(user("Naomi", ManagedBy::App), vec![identity("naomi-sub")])
            .unwrap();

        let found = cfg.find_user_by_oidc(ISSUER, "naomi-sub").unwrap();
        assert_eq!(found.name, "Naomi");
        assert!(cfg
            .find_user_by_oidc("https://other.test", "naomi-sub")
            .is_none());
    }

    #[test]
    fn set_user_id_works_for_config_users_and_rejects_unknown() {
        let cfg = test_config(vec![user("Holden", ManagedBy::Config)]);

        cfg.try_set_user_id("holden", "cr5id".to_owned()).unwrap();

        let stored = cfg.find_user("HOLDEN").unwrap();
        assert_eq!(stored.id.as_deref(), Some("cr5id"));
        assert_eq!(stored.managed_by, ManagedBy::Config);
        assert!(cfg.try_set_user_id("marco", "x".to_owned()).is_err());
    }

    #[test]
    fn name_and_email_checks_ignore_case() {
        let mut holden = user("Holden", ManagedBy::Config);
        holden.email = Some("Holden@Rocinante.test".to_owned());
        let cfg = test_config(vec![holden]);

        assert!(cfg.is_name_taken("hOLDEN"));
        assert!(!cfg.is_name_taken("naomi"));
        assert!(cfg.is_email_taken("holden@rocinante.test"));
        assert!(!cfg.is_email_taken("naomi@rocinante.test"));
    }
}
