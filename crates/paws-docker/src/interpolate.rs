//! Compose-style variable interpolation for `build.args` values.
//!
//! Docker Compose resolves `${VAR}` and friends against the environment before it
//! builds. paws reads the compose file itself, so it has to do the same, or the
//! literal `${NODE_VERSION:-24}` reaches the Dockerfile (issue #104).
//!
//! The rules follow compose-go's `template` package:
//!
//! | Form              | Result                                               |
//! |-------------------|------------------------------------------------------|
//! | `$VAR`, `${VAR}`  | the value, or empty if unset                         |
//! | `${VAR:-default}` | `default` if unset **or empty**                      |
//! | `${VAR-default}`  | `default` only if unset                              |
//! | `${VAR:+alt}`     | `alt` if set and non-empty, else empty               |
//! | `${VAR+alt}`      | `alt` if set, else empty                             |
//! | `${VAR:?err}`     | error with `err` if unset or empty                   |
//! | `${VAR?err}`      | error with `err` if unset                            |
//! | `$$`              | a literal `$`                                        |
//!
//! Defaults, alternatives and error messages are themselves interpolated, so
//! `${A:-${B:-x}}` nests the way it does in Compose. A `$` that starts none of
//! these forms is an invalid template, as it is in Compose.

use std::fmt;

/// Why a value could not be interpolated. Carries variable names and the
/// compose file's own error text, never an environment value.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum InterpolationError {
    /// `${VAR:?err}` / `${VAR?err}` with `VAR` missing a value.
    Required { name: String, message: String },
    /// A `$` that starts no valid form, or an unclosed `${`.
    InvalidTemplate { template: String },
}

impl fmt::Display for InterpolationError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Required { name, message } if message.is_empty() => {
                write!(f, "required variable {name} is missing a value")
            }
            Self::Required { name, message } => {
                write!(f, "required variable {name} is missing a value: {message}")
            }
            Self::InvalidTemplate { template } => {
                write!(f, "invalid interpolation format for {template:?}")
            }
        }
    }
}

impl std::error::Error for InterpolationError {}

/// Interpolates `input` against `env`, which returns `None` for an unset
/// variable and `Some("")` for one set to empty.
pub fn interpolate(
    input: &str,
    env: &dyn Fn(&str) -> Option<String>,
) -> Result<String, InterpolationError> {
    let invalid = || InterpolationError::InvalidTemplate {
        template: input.to_string(),
    };
    let mut out = String::with_capacity(input.len());
    let mut rest = input;

    while let Some(dollar) = rest.find('$') {
        out.push_str(&rest[..dollar]);
        let after = &rest[dollar + 1..];

        if let Some(tail) = after.strip_prefix('$') {
            out.push('$');
            rest = tail;
        } else if let Some(body_and_tail) = after.strip_prefix('{') {
            let close = matching_brace(body_and_tail).ok_or_else(invalid)?;
            out.push_str(&braced(&body_and_tail[..close], env, &invalid)?);
            rest = &body_and_tail[close + 1..];
        } else {
            let len = name_len(after);
            if len == 0 {
                return Err(invalid());
            }
            out.push_str(&env(&after[..len]).unwrap_or_default());
            rest = &after[len..];
        }
    }
    out.push_str(rest);
    Ok(out)
}

/// Length of the variable name at the start of `s`: `[_A-Za-z][_A-Za-z0-9]*`.
fn name_len(s: &str) -> usize {
    let mut chars = s.char_indices();
    match chars.next() {
        Some((_, c)) if c == '_' || c.is_ascii_alphabetic() => {}
        _ => return 0,
    }
    chars
        .find(|(_, c)| !(*c == '_' || c.is_ascii_alphanumeric()))
        .map_or(s.len(), |(i, _)| i)
}

/// Byte index of the `}` closing a `${` whose body starts `s`, skipping any
/// `${...}` nested in a default and any `$$` escape.
fn matching_brace(s: &str) -> Option<usize> {
    let bytes = s.as_bytes();
    let mut depth = 0usize;
    let mut i = 0;
    while i < bytes.len() {
        match bytes[i] {
            b'$' if bytes.get(i + 1) == Some(&b'$') => i += 1,
            b'$' if bytes.get(i + 1) == Some(&b'{') => {
                depth += 1;
                i += 1;
            }
            b'}' if depth == 0 => return Some(i),
            b'}' => depth -= 1,
            _ => {}
        }
        i += 1;
    }
    None
}

/// Resolves the body of one `${...}`.
fn braced(
    body: &str,
    env: &dyn Fn(&str) -> Option<String>,
    invalid: &dyn Fn() -> InterpolationError,
) -> Result<String, InterpolationError> {
    let len = name_len(body);
    if len == 0 {
        return Err(invalid());
    }
    let name = &body[..len];
    let op = &body[len..];
    let value = env(name);
    if op.is_empty() {
        return Ok(value.unwrap_or_default());
    }

    // `:` makes "set but empty" count as unset.
    let (colon, op) = op.strip_prefix(':').map_or((false, op), |op| (true, op));
    let has_value = value.as_ref().is_some_and(|v| !(colon && v.is_empty()));
    let mut op_chars = op.chars();
    let kind = op_chars.next().ok_or_else(invalid)?;
    let arg = op_chars.as_str();

    match kind {
        '-' | '?' if has_value => Ok(value.unwrap_or_default()),
        '-' => interpolate(arg, env),
        '+' if has_value => interpolate(arg, env),
        '+' => Ok(String::new()),
        '?' => Err(InterpolationError::Required {
            name: name.to_string(),
            message: interpolate(arg, env)?,
        }),
        _ => Err(invalid()),
    }
}

#[cfg(test)]
// Compose templates (`${V:-24}`) read to clippy like format arguments.
#[allow(clippy::literal_string_with_formatting_args)]
mod tests {
    use super::*;
    use std::collections::HashMap;

    fn env_of(pairs: &[(&str, &str)]) -> impl Fn(&str) -> Option<String> {
        let map: HashMap<String, String> = pairs
            .iter()
            .map(|(k, v)| ((*k).to_string(), (*v).to_string()))
            .collect();
        move |name| map.get(name).cloned()
    }

    fn run(input: &str, pairs: &[(&str, &str)]) -> Result<String, InterpolationError> {
        interpolate(input, &env_of(pairs))
    }

    #[test]
    fn plain_text_passes_through() {
        assert_eq!(run("node:24-trixie", &[]).unwrap(), "node:24-trixie");
    }

    #[test]
    fn bare_and_braced_names_take_the_env_value_or_empty() {
        let env = [("SHA", "abc123")];
        assert_eq!(run("$SHA", &env).unwrap(), "abc123");
        assert_eq!(run("${SHA}", &env).unwrap(), "abc123");
        assert_eq!(run("v-$SHA-x", &env).unwrap(), "v-abc123-x");
        assert_eq!(run("$UNSET", &env).unwrap(), "");
        assert_eq!(run("${UNSET}", &env).unwrap(), "");
    }

    #[test]
    fn a_bare_name_stops_at_the_first_non_name_character() {
        assert_eq!(run("$A.b", &[("A", "1")]).unwrap(), "1.b");
        assert_eq!(run("$A_B", &[("A", "1"), ("A_B", "2")]).unwrap(), "2");
    }

    #[test]
    fn colon_dash_defaults_when_unset_or_empty() {
        assert_eq!(run("${V:-24}", &[]).unwrap(), "24");
        assert_eq!(run("${V:-24}", &[("V", "")]).unwrap(), "24");
        assert_eq!(run("${V:-24}", &[("V", "22")]).unwrap(), "22");
        assert_eq!(run("${V:-}", &[]).unwrap(), "");
    }

    #[test]
    fn dash_defaults_only_when_unset() {
        assert_eq!(run("${V-24}", &[]).unwrap(), "24");
        assert_eq!(run("${V-24}", &[("V", "")]).unwrap(), "");
        assert_eq!(run("${V-24}", &[("V", "22")]).unwrap(), "22");
    }

    #[test]
    fn plus_forms_substitute_the_alternative_when_set() {
        assert_eq!(run("${V:+yes}", &[("V", "1")]).unwrap(), "yes");
        assert_eq!(run("${V:+yes}", &[("V", "")]).unwrap(), "");
        assert_eq!(run("${V+yes}", &[("V", "")]).unwrap(), "yes");
        assert_eq!(run("${V+yes}", &[]).unwrap(), "");
    }

    #[test]
    fn colon_question_errors_when_unset_or_empty() {
        let expected = InterpolationError::Required {
            name: "V".into(),
            message: "set V".into(),
        };
        assert_eq!(run("${V:?set V}", &[]), Err(expected.clone()));
        assert_eq!(run("${V:?set V}", &[("V", "")]), Err(expected));
        assert_eq!(run("${V:?set V}", &[("V", "1")]).unwrap(), "1");
    }

    #[test]
    fn question_errors_only_when_unset() {
        assert_eq!(
            run("${V?}", &[]),
            Err(InterpolationError::Required {
                name: "V".into(),
                message: String::new(),
            })
        );
        assert_eq!(run("${V?oops}", &[("V", "")]).unwrap(), "");
    }

    #[test]
    fn required_error_names_the_variable_not_its_value() {
        let err = run("${TOKEN:?needs a token}", &[("TOKEN", "")]).unwrap_err();
        assert_eq!(
            err.to_string(),
            "required variable TOKEN is missing a value: needs a token"
        );
    }

    #[test]
    fn double_dollar_is_a_literal_dollar() {
        assert_eq!(run("$$", &[]).unwrap(), "$");
        assert_eq!(run("$${V}", &[("V", "x")]).unwrap(), "${V}");
        assert_eq!(run("a$$$V", &[("V", "x")]).unwrap(), "a$x");
    }

    #[test]
    fn defaults_are_interpolated_and_may_nest() {
        assert_eq!(run("${A:-${B:-x}}", &[]).unwrap(), "x");
        assert_eq!(run("${A:-${B:-x}}", &[("B", "b")]).unwrap(), "b");
        assert_eq!(run("${A:-pre-$B}", &[("B", "b")]).unwrap(), "pre-b");
        assert_eq!(run("${A:-a$$b}", &[]).unwrap(), "a$b");
    }

    #[test]
    fn the_issue_104_reproduction_resolves() {
        assert_eq!(
            run("node:${NODE_VERSION:-24}-trixie-slim", &[]).unwrap(),
            "node:24-trixie-slim"
        );
    }

    #[test]
    fn malformed_templates_are_errors() {
        for bad in [
            "$", "a$", "$1", "${", "${V", "${}", "${1}", "${V:}", "${V!x}",
        ] {
            assert!(
                matches!(
                    run(bad, &[]),
                    Err(InterpolationError::InvalidTemplate { .. })
                ),
                "{bad:?} should be an invalid template"
            );
        }
    }
}
