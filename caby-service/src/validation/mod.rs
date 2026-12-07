use std::fmt;

use email_address::EmailAddress;

use crate::error::Result;

pub mod prefabs;

#[derive(Debug)]
pub struct ValidationError(pub String);

#[derive(Debug)]
pub struct ValidationErrors(Vec<ValidationError>);

impl fmt::Display for ValidationErrors {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        for (i, err) in self.0.iter().enumerate() {
            if i > 0 {
                writeln!(f)?;
            }
            write!(f, "{}", err.0)?;
        }
        Ok(())
    }
}

impl std::error::Error for ValidationErrors {}

pub type RuleGroup<T> = Vec<Rule<T>>;

pub fn exec_group<T: Copy>(group: &RuleGroup<T>, value: T) -> ValidationErrors {
    ValidationErrors(group.iter().filter_map(|rule| rule(value)).collect())
}

pub type RuleStack<T> = Vec<RuleGroup<T>>;

pub fn exec_stack<T: Copy>(stack: &RuleStack<T>, value: T) -> Option<ValidationErrors> {
    for group in stack {
        let res = exec_group(group, value);
        if !res.0.is_empty() {
            return Some(res);
        }
    }
    None
}

pub fn exec_stack_optional<T: Copy>(
    stack: &RuleStack<T>,
    value: Option<T>,
) -> Option<ValidationErrors> {
    value.and_then(|v| exec_stack(stack, v))
}

pub type Rule<T> = Box<dyn Fn(T) -> Option<ValidationError>>;

pub fn max<'a>(value: usize) -> Rule<&'a str> {
    Box::new(move |s: &str| {
        if s.len() > value {
            return Some(ValidationError(format!(
                "must be less than {} characters",
                value
            )));
        }
        None
    })
}

pub fn min<'a>(value: usize) -> Rule<&'a str> {
    Box::new(move |s: &str| {
        if s.len() < value {
            return Some(ValidationError(format!(
                "must be at least {} characters",
                value
            )));
        }
        None
    })
}

pub fn len<'a>(value: usize) -> Rule<&'a str> {
    Box::new(move |s: &str| {
        if s.len() != value {
            return Some(ValidationError(format!(
                "must be exactly {} characters",
                value
            )));
        }
        None
    })
}

pub fn no_whitespace<'a>() -> Rule<&'a str> {
    Box::new(|s: &str| {
        if s.contains(char::is_whitespace) {
            return Some(ValidationError("must not contain whitespace".to_string()));
        }
        None
    })
}

pub fn trimmed<'a>() -> Rule<&'a str> {
    Box::new(|s: &str| {
        if s.starts_with(char::is_whitespace) || s.ends_with(char::is_whitespace) {
            return Some(ValidationError(
                "must not contain leading or trailing spaces".to_string(),
            ));
        }
        None
    })
}

pub fn no_slash<'a>() -> Rule<&'a str> {
    Box::new(|s: &str| {
        if s.contains('/') {
            return Some(ValidationError("must not contain slashes".to_string()));
        }
        None
    })
}

pub fn is_url_safe_char(c: char) -> bool {
    c.is_ascii_alphanumeric() || matches!(c, '.' | '_' | '-')
}

pub fn url_safe<'a>() -> Rule<&'a str> {
    Box::new(|s: &str| {
        if !s.chars().all(is_url_safe_char) {
            return Some(ValidationError(
                "must only contain letters, digits, '.', '_' or '-'".to_string(),
            ));
        }
        None
    })
}

pub fn starts_alphanumeric<'a>() -> Rule<&'a str> {
    Box::new(|s: &str| {
        if !s.starts_with(|c: char| c.is_ascii_alphanumeric()) {
            return Some(ValidationError(
                "must start with a letter or digit".to_string(),
            ));
        }
        None
    })
}

pub fn no_trailing_dot<'a>() -> Rule<&'a str> {
    Box::new(|s: &str| {
        if s.ends_with('.') {
            return Some(ValidationError("must not end with '.'".to_string()));
        }
        None
    })
}

pub fn email<'a>() -> Rule<&'a str> {
    Box::new(|s: &str| {
        if !EmailAddress::is_valid(s) {
            return Some(ValidationError("invalid email address".to_string()));
        }
        None
    })
}
