use crate::validation::*;

// todo: figure out how to make const/statics from these

pub const USERNAME_MAX_LEN: usize = 64;

pub fn username_validation<'a>() -> RuleStack<&'a str> {
    vec![{
        vec![
            max(USERNAME_MAX_LEN),
            min(2),
            url_safe(),
            starts_alphanumeric(),
            no_trailing_dot(),
        ]
    }]
}

pub fn sanitize_username(raw: &str) -> Option<String> {
    let kept: String = raw
        .chars()
        .map(|c| if c.is_whitespace() { '-' } else { c })
        .filter(|c| is_url_safe_char(*c))
        .collect();
    let trimmed = kept
        .trim_start_matches(|c: char| !c.is_ascii_alphanumeric())
        .chars()
        .take(USERNAME_MAX_LEN)
        .collect::<String>();
    let name = trimmed.trim_end_matches('.');

    let rules = username_validation();
    if exec_stack(&rules, name).is_some() {
        return None;
    }
    Some(name.to_owned())
}

pub fn email_validation<'a>() -> RuleStack<&'a str> {
    vec![{ vec![email()] }]
}

pub fn activation_token_validation<'a>() -> RuleStack<&'a str> {
    vec![{ vec![len(64), no_whitespace()] }]
}

#[cfg(test)]
mod tests {
    use super::*;

    fn is_valid_username(name: &str) -> bool {
        exec_stack(&username_validation(), name).is_none()
    }

    #[test]
    fn username_accepts_url_safe_names_with_case() {
        for name in [
            "holden",
            "Holden",
            "naomi.nagata",
            "amos_burton",
            "rocinante-2",
            "a1",
        ] {
            assert!(is_valid_username(name), "{name}");
        }
    }

    #[test]
    fn username_rejects_path_and_shell_hazards() {
        for name in [
            ".",
            "..",
            ".holden",
            "-rf",
            "holden.",
            "a/b",
            "a\\b",
            "holden burton",
            "héctor",
            "h",
        ] {
            assert!(!is_valid_username(name), "{name}");
        }
        assert!(!is_valid_username(&"a".repeat(USERNAME_MAX_LEN + 1)));
    }

    #[test]
    fn sanitize_username_drops_disallowed_characters() {
        assert_eq!(sanitize_username("Holden").as_deref(), Some("Holden"));
        assert_eq!(
            sanitize_username("Brave Otter").as_deref(),
            Some("Brave-Otter")
        );
        assert_eq!(sanitize_username("../naomi/").as_deref(), Some("naomi"));
        assert_eq!(sanitize_username("amos.").as_deref(), Some("amos"));
        assert_eq!(sanitize_username("héctor").as_deref(), Some("hctor"));
    }

    #[test]
    fn sanitize_username_gives_up_when_nothing_valid_remains() {
        for raw in ["", "..", "é", "-_-", "x"] {
            assert_eq!(sanitize_username(raw), None, "{raw}");
        }
    }

    #[test]
    fn sanitize_username_caps_length() {
        let long = "a".repeat(USERNAME_MAX_LEN + 10);
        assert_eq!(sanitize_username(&long).unwrap().len(), USERNAME_MAX_LEN);
    }
}
