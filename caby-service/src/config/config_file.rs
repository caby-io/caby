use crate::{
    config::{ManagedBy, SpaceConfig, UserConfig, UserSpaceConfig},
    validation::{
        self,
        prefabs::{activation_token_validation, email_validation, username_validation},
    },
    Result,
};
use anyhow::{anyhow, Context};
use nest_struct::nest_struct;
use std::{
    collections::HashSet,
    env::var,
    path::{Path, PathBuf},
};
use tokio::fs;
use tracing::warn;
use yaml_rust2::{Yaml, YamlLoader};

// TODO: saphyr

const CONFIG_FILE_NAME: &str = "config.yaml";

#[derive(Default)]
#[nest_struct]
pub struct ConfigFile {
    pub urls: Option<
        nest! {
            pub struct ConfigFileUrls {
                pub backend: Option<String>,
                pub frontend: Option<String>,
            }
        },
    >,
    pub auth: Option<
        nest! {
            pub struct ConfigFileAuth {
                pub passwords: Option<nest! {
                    pub struct ConfigFileAuthPasswords {
                        pub enabled: Option<bool>,
                    }
                }>,
                pub oidc: Option<nest! {
                    pub struct ConfigFileOidc {
                        pub client_id: Option<String>,
                        pub client_secret: Option<String>,
                        pub redirect_uri: Option<String>,
                        pub post_login_redirect: Option<String>,
                        pub issuer_url: Option<String>,
                        pub authorization_endpoint: Option<String>,
                        pub token_endpoint: Option<String>,
                        pub jwks_uri: Option<String>,
                        pub userinfo_endpoint: Option<String>,
                    }
                }>,
            }
        },
    >,
    pub img_thumbs: Option<
        nest! {
            pub struct ConfigFileImgThumbs {
                pub max_edge: Option<u32>,
            }
        },
    >,
    pub spaces: Vec<
        nest! {
            pub struct ConfigFileSpace {
                pub name: String,
                pub display: Option<String>,
                pub paths: Option<nest! {
                    pub struct ConfigFilePaths {
                        pub base: Option<PathBuf>,
                        pub live: Option<PathBuf>,
                        pub meta: Option<PathBuf>,
                        pub uploads: Option<PathBuf>,
                    }
                }>,
                pub managed: Option<bool>,
                pub readonly: Option<bool>,
            }
        },
    >,
    pub users: Vec<
        nest! {
            pub struct ConfigFileUser {
                pub name: String,
                pub email: Option<String>,
                pub activation_token: Option<String>,
                pub spaces: Vec<UserSpaceConfig>,
            }
        },
    >,
}

impl ConfigFileSpace {
    pub fn into_space_config(self, spaces_path: &Path) -> SpaceConfig {
        let (base, live, meta, uploads) = match self.paths {
            Some(p) => (p.base, p.live, p.meta, p.uploads),
            None => (None, None, None, None),
        };

        let base = base.unwrap_or_else(|| spaces_path.join(&self.name));
        let managed = self.managed.unwrap_or(true);
        let readonly = self.readonly.unwrap_or(false);

        SpaceConfig {
            display: self.display.unwrap_or_else(|| self.name.clone()),

            live: live.unwrap_or_else(|| base.join("live")),
            meta: meta.unwrap_or_else(|| base.join("meta")),
            uploads: uploads.unwrap_or_else(|| base.join("uploads")),

            managed,
            readonly,

            name: self.name,
        }
    }
}

impl ConfigFileUser {
    pub fn into_user_config(self, users_path: &Path) -> UserConfig {
        UserConfig {
            path: users_path.join(self.name.to_lowercase()),
            name: self.name,
            email: self.email,
            activation_token: self.activation_token,
            spaces: self.spaces,
            managed_by: ManagedBy::Config,
            id: None,
        }
    }
}

pub fn get_config_path() -> Result<PathBuf> {
    if let Ok(configs_path) = var("CABY_CONFIG_PATH") {
        return Ok(PathBuf::from(configs_path));
    }

    if let Ok(home_path) = var("CABY_HOME_PATH") {
        return Ok(Path::new(&home_path).join(CONFIG_FILE_NAME));
    }

    Err(anyhow!("could not find a valid config location")
        .context(format!("CABY_HOME_PATH: {:?}", var("CABY_HOME_PATH")))
        .context(format!("CABY_CONFIG_PATH: {:?}", var("CABY_CONFIG_PATH"))))
}

fn parse_urls_section(config_yaml: &Yaml) -> Result<Option<ConfigFileUrls>> {
    let urls_yaml = match &config_yaml["urls"] {
        Yaml::BadValue | Yaml::Null => return Ok(None),
        Yaml::Hash(_) => &config_yaml["urls"],
        _ => return Err(anyhow!(".urls must be a map")),
    };

    let backend = match &urls_yaml["backend"] {
        Yaml::BadValue | Yaml::Null => None,
        Yaml::String(s) => Some(s.clone()),
        _ => return Err(anyhow!(".urls.backend must be a string")),
    };

    let frontend = match &urls_yaml["frontend"] {
        Yaml::BadValue | Yaml::Null => None,
        Yaml::String(s) => Some(s.clone()),
        _ => return Err(anyhow!(".urls.frontend must be a string")),
    };

    Ok(Some(ConfigFileUrls { backend, frontend }))
}

fn parse_auth_section(config_yaml: &Yaml) -> Result<Option<ConfigFileAuth>> {
    let auth_yaml = match &config_yaml["auth"] {
        Yaml::BadValue | Yaml::Null => return Ok(None),
        Yaml::Hash(_) => &config_yaml["auth"],
        _ => return Err(anyhow!(".auth must be a map")),
    };

    let passwords = parse_auth_passwords_section(auth_yaml)?;
    let oidc = parse_auth_oidc_section(auth_yaml)?;

    Ok(Some(ConfigFileAuth { passwords, oidc }))
}

fn parse_auth_passwords_section(auth_yaml: &Yaml) -> Result<Option<ConfigFileAuthPasswords>> {
    let passwords_yaml = match &auth_yaml["passwords"] {
        Yaml::BadValue | Yaml::Null => return Ok(None),
        Yaml::Hash(_) => &auth_yaml["passwords"],
        _ => return Err(anyhow!(".auth.passwords must be a map")),
    };

    let enabled = match &passwords_yaml["enabled"] {
        Yaml::BadValue | Yaml::Null => None,
        Yaml::Boolean(b) => Some(*b),
        _ => return Err(anyhow!(".auth.passwords.enabled must be a bool")),
    };

    Ok(Some(ConfigFileAuthPasswords { enabled }))
}

// todo: warn user when they set client_secret via yaml
fn parse_auth_oidc_section(auth_yaml: &Yaml) -> Result<Option<ConfigFileOidc>> {
    let oidc_yaml = match &auth_yaml["oidc"] {
        Yaml::BadValue | Yaml::Null => return Ok(None),
        Yaml::Hash(_) => &auth_yaml["oidc"],
        _ => return Err(anyhow!(".auth.oidc must be a map")),
    };

    let client_id = match &oidc_yaml["client_id"] {
        Yaml::BadValue | Yaml::Null => None,
        Yaml::String(s) => Some(s.clone()),
        _ => return Err(anyhow!(".auth.oidc.client_id must be a string")),
    };

    let client_secret = match &oidc_yaml["client_secret"] {
        Yaml::BadValue | Yaml::Null => None,
        Yaml::String(s) => Some(s.clone()),
        _ => return Err(anyhow!(".auth.oidc.client_secret must be a string")),
    };

    let redirect_uri = match &oidc_yaml["redirect_uri"] {
        Yaml::BadValue | Yaml::Null => None,
        Yaml::String(s) => Some(s.clone()),
        _ => return Err(anyhow!(".auth.oidc.redirect_uri must be a string")),
    };

    let post_login_redirect = match &oidc_yaml["post_login_redirect"] {
        Yaml::BadValue | Yaml::Null => None,
        Yaml::String(s) => Some(s.clone()),
        _ => return Err(anyhow!(".auth.oidc.post_login_redirect must be a string")),
    };

    let issuer_url = match &oidc_yaml["issuer_url"] {
        Yaml::BadValue | Yaml::Null => None,
        Yaml::String(s) => Some(s.clone()),
        _ => return Err(anyhow!(".auth.oidc.issuer_url must be a string")),
    };

    let authorization_endpoint = match &oidc_yaml["authorization_endpoint"] {
        Yaml::BadValue | Yaml::Null => None,
        Yaml::String(s) => Some(s.clone()),
        _ => {
            return Err(anyhow!(
                ".auth.oidc.authorization_endpoint must be a string"
            ))
        }
    };

    let token_endpoint = match &oidc_yaml["token_endpoint"] {
        Yaml::BadValue | Yaml::Null => None,
        Yaml::String(s) => Some(s.clone()),
        _ => return Err(anyhow!(".auth.oidc.token_endpoint must be a string")),
    };

    let jwks_uri = match &oidc_yaml["jwks_uri"] {
        Yaml::BadValue | Yaml::Null => None,
        Yaml::String(s) => Some(s.clone()),
        _ => return Err(anyhow!(".auth.oidc.jwks_uri must be a string")),
    };

    let userinfo_endpoint = match &oidc_yaml["userinfo_endpoint"] {
        Yaml::BadValue | Yaml::Null => None,
        Yaml::String(s) => Some(s.clone()),
        _ => return Err(anyhow!(".auth.oidc.userinfo_endpoint must be a string")),
    };

    Ok(Some(ConfigFileOidc {
        client_id,
        client_secret,
        redirect_uri,
        post_login_redirect,
        issuer_url,
        authorization_endpoint,
        token_endpoint,
        jwks_uri,
        userinfo_endpoint,
    }))
}

fn parse_img_thumbs_section(config_yaml: &Yaml) -> Result<Option<ConfigFileImgThumbs>> {
    let img_thumbs_yaml = match &config_yaml["img_thumbs"] {
        Yaml::BadValue | Yaml::Null => return Ok(None),
        Yaml::Hash(_) => &config_yaml["img_thumbs"],
        _ => return Err(anyhow!(".img_thumbs must be a map")),
    };

    let max_edge = match &img_thumbs_yaml["max_edge"] {
        Yaml::BadValue | Yaml::Null => None,
        Yaml::Integer(i) if *i > 0 && *i <= u32::MAX as i64 => Some(*i as u32),
        Yaml::Integer(_) => {
            return Err(anyhow!(
                ".img_thumbs.max_edge must be a positive integer that fits in u32"
            ))
        }
        _ => return Err(anyhow!(".img_thumbs.max_edge must be a positive integer")),
    };

    Ok(Some(ConfigFileImgThumbs { max_edge }))
}

fn parse_space_paths(space: &Yaml, name: &str) -> Result<Option<ConfigFilePaths>> {
    let paths_yaml = match &space["paths"] {
        Yaml::BadValue | Yaml::Null => return Ok(None),
        Yaml::Hash(_) => &space["paths"],
        _ => return Err(anyhow!(".spaces.{}.paths must be a map", name)),
    };

    let parse_path = |key: &str| match &paths_yaml[key] {
        Yaml::BadValue | Yaml::Null => Ok(None),
        Yaml::String(s) => Ok(Some(PathBuf::from(s))),
        _ => Err(anyhow!(".spaces.{}.paths.{} must be a string", name, key)),
    };

    Ok(Some(ConfigFilePaths {
        base: parse_path("base")?,
        live: parse_path("live")?,
        meta: parse_path("meta")?,
        uploads: parse_path("uploads")?,
    }))
}

fn parse_spaces_section(config_yaml: &Yaml) -> Result<Vec<ConfigFileSpace>> {
    let mut spaces = vec![];
    let mut spacenames: HashSet<String> = HashSet::new();

    let spaces_yaml = match &config_yaml["spaces"] {
        Yaml::Array(arr) => arr,
        Yaml::BadValue | Yaml::Null => return Err(anyhow!(".spaces is required")),
        _ => return Err(anyhow!(".spaces must be an array")),
    };

    for (i, space) in spaces_yaml.iter().enumerate() {
        let name = match &space["name"] {
            Yaml::String(s) => s.as_str(),
            Yaml::BadValue | Yaml::Null => return Err(anyhow!(".spaces[{}].name is required", i)),
            _ => return Err(anyhow!(".spaces[{}].name must be a string", i)),
        };

        if !spacenames.insert(name.to_string()) {
            return Err(anyhow!("duplicate space name '{}' at .spaces[{}]", name, i));
        }

        let display = match &space["display"] {
            Yaml::BadValue | Yaml::Null => None,
            Yaml::String(s) => Some(s.clone()),
            _ => return Err(anyhow!(".spaces.{}.display must be a string", name)),
        };

        let paths = parse_space_paths(space, name)?;

        let managed = match &space["managed"] {
            Yaml::BadValue | Yaml::Null => None,
            Yaml::Boolean(b) => Some(*b),
            _ => return Err(anyhow!(".spaces.{}.managed must be a bool", name)),
        };

        let readonly = match &space["readonly"] {
            Yaml::BadValue | Yaml::Null => None,
            Yaml::Boolean(b) => Some(*b),
            _ => return Err(anyhow!(".spaces.{}.readonly must be a bool", name)),
        };

        spaces.push(ConfigFileSpace {
            name: name.to_string(),
            display,
            paths,
            managed,
            readonly,
        });
    }

    Ok(spaces)
}

fn parse_users_section(
    config_yaml: &Yaml,
    spaces: &[ConfigFileSpace],
) -> Result<Vec<ConfigFileUser>> {
    let mut users = vec![];
    let mut usernames: HashSet<String> = HashSet::new();
    let mut emails: HashSet<String> = HashSet::new();

    let users_yaml = match &config_yaml["users"] {
        Yaml::BadValue | Yaml::Null => return Ok(users),
        Yaml::Array(arr) => arr,
        _ => return Err(anyhow!(".users must be an array")),
    };

    for (i, user) in users_yaml.iter().enumerate() {
        let name = match &user["name"] {
            Yaml::String(s) => s.as_str(),
            Yaml::BadValue | Yaml::Null => return Err(anyhow!(".users[{}].name is missing", i)),
            _ => return Err(anyhow!(".users[{}].name must be a string", i)),
        };
        if let Some(errs) = validation::exec_stack(&username_validation(), name) {
            return Err(
                anyhow!("{}", errs).context(format!("username '{}' failed validation", name))
            );
        };

        if !usernames.insert(name.to_lowercase()) {
            return Err(anyhow!("duplicate user name '{}' at .users[{}]", name, i));
        }

        let email = match &user["email"] {
            Yaml::BadValue | Yaml::Null => None,
            Yaml::String(s) => Some(s.clone()),
            _ => return Err(anyhow!(".users.{}.email must be a string", name)),
        };
        if let Some(errs) = validation::exec_stack_optional(&email_validation(), email.as_deref()) {
            return Err(anyhow!("{}", errs).context(format!(
                ".users.{}.email: '{}' failed validation",
                name,
                email.as_ref().unwrap()
            )));
        }
        if let Some(e) = &email {
            if !emails.insert(e.to_lowercase()) {
                return Err(anyhow!("duplicate email '{}' at .users[{}]", e, i));
            }
        }

        let activation_token = match &user["activation_token"] {
            Yaml::BadValue | Yaml::Null => None,
            Yaml::String(s) => Some(s.clone()),
            _ => return Err(anyhow!(".users.{}.activation_token must be a string", name)),
        };
        if let Some(errs) = validation::exec_stack_optional(
            &activation_token_validation(),
            activation_token.as_deref(),
        ) {
            return Err(anyhow!("{}", errs).context(format!(
                ".users.{}.activation_token: '{}' failed validation",
                name,
                activation_token.as_ref().unwrap()
            )));
        }

        let mut user_spaces = vec![];

        let user_spaces_yaml = match &user["spaces"] {
            Yaml::Array(arr) => arr,
            Yaml::BadValue | Yaml::Null => {
                return Err(anyhow!(".users.{}.spaces section is missing", name))
            }
            _ => return Err(anyhow!(".users.{}.spaces must be an array/list", name)),
        };

        for (j, space) in user_spaces_yaml.iter().enumerate() {
            let space_name = match &space["name"] {
                Yaml::String(s) => s.as_str(),
                Yaml::BadValue | Yaml::Null => {
                    return Err(anyhow!(".users.{}.spaces[{}].name is missing", name, j))
                }
                _ => {
                    return Err(anyhow!(
                        ".users.{}.spaces[{}].name must be a string",
                        name,
                        j
                    ))
                }
            };

            if !spaces.iter().any(|s| s.name == space_name) {
                warn!(
                    "config: user '{}' has access to a space that does not exist: '{}'",
                    name, space_name
                )
            }

            user_spaces.push(UserSpaceConfig {
                name: space_name.to_string(),
                permissions: vec![],
            });
        }

        users.push(ConfigFileUser {
            name: name.to_string(),
            email,
            activation_token,
            spaces: user_spaces,
        })
    }

    Ok(users)
}

impl ConfigFile {
    pub async fn new_from_path(path: PathBuf) -> Result<ConfigFile> {
        let content = fs::read_to_string(&path).await.map_err(|err| {
            anyhow!(err).context(format!("could not read config file {:?}", path))
        })?;
        let docs = YamlLoader::load_from_str(&content)
            .map_err(|err| anyhow!(err).context("could not parse config file as yaml"))?;

        if docs.is_empty() {
            return Err(anyhow!("config file is empty"));
        }

        let config_yaml = &docs[0];

        let invalid_config_context = || format!("invalid config {:?}", path);
        let urls = parse_urls_section(config_yaml).with_context(invalid_config_context)?;
        let auth = parse_auth_section(config_yaml).with_context(invalid_config_context)?;
        let img_thumbs =
            parse_img_thumbs_section(config_yaml).with_context(invalid_config_context)?;
        let spaces = parse_spaces_section(config_yaml).with_context(invalid_config_context)?;
        let users =
            parse_users_section(config_yaml, &spaces).with_context(invalid_config_context)?;

        Ok(ConfigFile {
            urls,
            auth,
            img_thumbs,
            spaces,
            users,
        })
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn parse_users(yaml: &str) -> Result<Vec<ConfigFileUser>> {
        let docs = YamlLoader::load_from_str(yaml).unwrap();
        parse_users_section(&docs[0], &[])
    }

    #[test]
    fn users_reject_duplicate_emails_ignoring_case() {
        let err = parse_users(
            "users:
  - name: holden
    email: holden@rocinante.test
    spaces: []
  - name: naomi
    email: Holden@Rocinante.test
    spaces: []",
        )
        .err()
        .unwrap();

        assert!(err.to_string().contains("duplicate email"));
    }

    #[test]
    fn users_allow_distinct_and_missing_emails() {
        let users = parse_users(
            "users:
  - name: holden
    email: holden@rocinante.test
    spaces: []
  - name: naomi
    spaces: []
  - name: amos
    spaces: []",
        )
        .unwrap();

        assert_eq!(users.len(), 3);
    }

    #[test]
    fn user_path_is_lowercase_and_name_keeps_case() {
        let users = parse_users(
            "users:
  - name: Holden
    spaces: []",
        )
        .unwrap();

        let user = users
            .into_iter()
            .next()
            .unwrap()
            .into_user_config(Path::new("/users"));

        assert_eq!(user.name, "Holden");
        assert_eq!(user.path, Path::new("/users/holden"));
    }
}
