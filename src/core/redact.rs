//! Redaction of shell commands before they are shown to a model or a person.

/// Maximum number of characters kept in a sanitized command.
pub const MAX_COMMAND_CHARS: usize = 200;

const SECRET_MARKERS: [&str; 4] = ["KEY", "TOKEN", "SECRET", "PASSWORD"];

/// Sanitize a shell command for display:
///
/// 1. Replace `\n`, `\r`, `\t` with a space.
/// 2. Mask values assigned to identifiers that look like secrets
///    (contain `KEY`, `TOKEN`, `SECRET` or `PASSWORD`, case-insensitive).
/// 3. Truncate to at most `max` chars, appending `…` when cut.
pub fn sanitize_command(cmd: &str, max: usize) -> String {
    if max == 0 {
        return String::new();
    }

    // Step 1: normalize whitespace.
    let mut normalized = String::with_capacity(cmd.len());
    for c in cmd.chars() {
        match c {
            '\n' | '\r' | '\t' => normalized.push(' '),
            _ => normalized.push(c),
        }
    }

    // Step 2: mask secrets.
    let masked = mask_secrets(&normalized);

    // Step 3: truncate.
    let count = masked.chars().count();
    if count <= max {
        return masked;
    }
    let keep = max - 1;
    let mut out: String = masked.chars().take(keep).collect();
    out.push('…');
    out
}

fn is_ident_char(c: char) -> bool {
    c.is_ascii_alphanumeric() || c == '_' || c == '-'
}

fn is_value_terminator(c: char) -> bool {
    c.is_whitespace() || matches!(c, ';' | '&' | '|' | ')')
}

fn mask_secrets(s: &str) -> String {
    let chars: Vec<char> = s.chars().collect();
    let mut out = String::with_capacity(s.len());
    let mut i = 0usize;
    while i < chars.len() {
        let c = chars[i];
        if c != '=' {
            out.push(c);
            i += 1;
            continue;
        }

        // Scan left from `=` to find the identifier immediately before it.
        let mut start = i;
        while start > 0 && is_ident_char(chars[start - 1]) {
            start -= 1;
        }
        let ident: String = chars[start..i].iter().collect();
        let is_secret = !ident.is_empty() && {
            let upper = ident.to_ascii_uppercase();
            SECRET_MARKERS.iter().any(|m| upper.contains(m))
        };

        if !is_secret {
            out.push('=');
            i += 1;
            continue;
        }

        // Emit `=` and mask the value.
        out.push('=');
        i += 1;
        if i >= chars.len() {
            break;
        }

        let first = chars[i];
        if first == '"' || first == '\'' {
            let quote = first;
            i += 1;
            while i < chars.len() && chars[i] != quote {
                i += 1;
            }
            if i < chars.len() {
                // Skip the closing quote.
                i += 1;
            }
        } else {
            while i < chars.len() && !is_value_terminator(chars[i]) {
                i += 1;
            }
        }
        out.push_str("***");
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn masks_export_api_key() {
        assert_eq!(
            sanitize_command("export API_KEY=sk-123 && make", MAX_COMMAND_CHARS),
            "export API_KEY=*** && make"
        );
    }

    #[test]
    fn masks_quoted_token() {
        assert_eq!(
            sanitize_command("OPENAI_TOKEN=\"a b c\" run", MAX_COMMAND_CHARS),
            "OPENAI_TOKEN=*** run"
        );
    }

    #[test]
    fn masks_password_flag() {
        assert_eq!(
            sanitize_command("mysql --password=hunter2 db", MAX_COMMAND_CHARS),
            "mysql --password=*** db"
        );
    }

    #[test]
    fn masks_single_quoted_secret() {
        assert_eq!(
            sanitize_command("my_secret='x y';ls", MAX_COMMAND_CHARS),
            "my_secret=***;ls"
        );
    }

    #[test]
    fn leaves_non_secret_untouched() {
        assert_eq!(
            sanitize_command("FOO=bar baz", MAX_COMMAND_CHARS),
            "FOO=bar baz"
        );
    }

    #[test]
    fn replaces_newlines() {
        assert_eq!(sanitize_command("a\nb", MAX_COMMAND_CHARS), "a b");
    }

    #[test]
    fn truncates_to_max_with_ellipsis() {
        let long = "x".repeat(1000);
        let out = sanitize_command(&long, MAX_COMMAND_CHARS);
        assert_eq!(out.chars().count(), MAX_COMMAND_CHARS);
        assert!(out.ends_with('…'));
    }

    #[test]
    fn masks_before_truncation() {
        // Secret value placed near the end so truncation would otherwise cut it.
        let mut cmd = String::new();
        cmd.push_str(&"a".repeat(180));
        cmd.push_str(" API_KEY=supersecretvalue");
        let out = sanitize_command(&cmd, MAX_COMMAND_CHARS);
        assert!(!out.contains("supersecretvalue"), "got: {out}");
        assert!(out.contains("API_KEY=***"), "got: {out}");
    }

    #[test]
    fn max_zero_returns_empty() {
        assert_eq!(sanitize_command("anything", 0), "");
    }
}
