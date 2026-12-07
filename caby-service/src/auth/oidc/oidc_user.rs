use anyhow::anyhow;
use jiff::Timestamp;
use openidconnect::core::CoreIdTokenClaims;

use crate::{
    config::{Config, ManagedBy, UserConfig},
    user::{
        user_name_generator::calculate_name,
        user_store::{
            try_create_account_dir, try_write_account, try_write_oidc, AccountFile, OidcFile,
            OidcIdentity,
        },
        Account,
    },
    validation::prefabs::{sanitize_username, USERNAME_MAX_LEN},
    Result,
};

const MAX_NAME_ATTEMPTS: usize = 100;

pub fn resolve_display_name(claims: &CoreIdTokenClaims) -> String {
    claims
        .name()
        .and_then(|n| n.get(None))
        .map(|n| n.as_str().trim().to_string())
        .filter(|n| !n.is_empty())
        .unwrap_or_else(|| calculate_name(claims.subject().as_str()))
}

fn base_username(claims: &CoreIdTokenClaims) -> Result<String> {
    let preferred = claims.preferred_username().map(|u| u.as_str().to_owned());
    let email_local = claims
        .email()
        .and_then(|e| e.as_str().split('@').next().map(str::to_owned));
    let generated = Some(calculate_name(claims.subject().as_str()));

    [preferred, email_local, generated]
        .into_iter()
        .flatten()
        .find_map(|raw| sanitize_username(&raw))
        .ok_or_else(|| anyhow!("could not derive a username from OIDC claims"))
}

fn suffixed_username(base: &str, attempt: usize) -> String {
    if attempt == 1 {
        return base.to_owned();
    }
    let suffix = format!("-{}", attempt);
    let stem: String = base.chars().take(USERNAME_MAX_LEN - suffix.len()).collect();
    format!("{}{}", stem, suffix)
}

pub async fn try_provision_oidc_account(
    cfg: &Config,
    claims: &CoreIdTokenClaims,
) -> Result<Account> {
    let issuer = claims.issuer().to_string();
    let subject = claims.subject().to_string();
    let email = claims.email().map(|e| e.to_string());

    if let Some(email) = &email {
        if cfg.is_email_taken(email) {
            return Err(anyhow!(
                "OIDC email {} collides with an existing user",
                email
            ));
        }
    }

    let base = base_username(claims)?;
    let mut created = None;
    for attempt in 1..=MAX_NAME_ATTEMPTS {
        let candidate = suffixed_username(&base, attempt);
        if cfg.is_name_taken(&candidate) {
            continue;
        }
        if let Some(path) = try_create_account_dir(&cfg.users_path, &candidate).await? {
            created = Some((candidate, path));
            break;
        }
    }
    let Some((username, path)) = created else {
        return Err(anyhow!("could not find a free username for {}", base));
    };

    let account = AccountFile::new(Some(username.clone()), email.clone());
    try_write_account(&path, &account).await?;
    try_write_oidc(
        &path,
        &OidcFile {
            identities: vec![OidcIdentity {
                issuer: issuer.clone(),
                subject: subject.clone(),
                linked_at: Timestamp::now(),
            }],
        },
    )
    .await?;

    let user = UserConfig {
        name: username,
        path,
        email,
        activation_token: None,
        spaces: vec![],
        managed_by: ManagedBy::App,
        id: Some(account.id),
    };
    cfg.try_upsert_app_user(user.clone(), vec![(issuer, subject)])?;

    Ok((&user).into())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn suffix_keeps_name_within_max_len() {
        assert_eq!(suffixed_username("holden", 1), "holden");
        assert_eq!(suffixed_username("holden", 2), "holden-2");

        let long = "a".repeat(USERNAME_MAX_LEN);
        let suffixed = suffixed_username(&long, 12);
        assert_eq!(suffixed.len(), USERNAME_MAX_LEN);
        assert!(suffixed.ends_with("-12"));
    }
}
