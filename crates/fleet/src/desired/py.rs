//! Small helpers that reproduce the Python behaviour Runner Fleet relied on,
//! so scripts, messages and parsing stay byte-compatible with the original.

use serde_json::Value;

/// `shlex.quote`.
pub fn sh_quote(value: &str) -> String {
    if value.is_empty() {
        return "''".into();
    }
    let safe = value
        .chars()
        .all(|c| c.is_ascii_alphanumeric() || "_@%+=:,./-".contains(c));
    if safe {
        value.to_string()
    } else {
        format!("'{}'", value.replace('\'', "'\"'\"'"))
    }
}

/// PowerShell single-quoted literal. PowerShell also ends a single-quoted
/// string at the typographic quotes U+2018 to U+201B, so each of those is
/// doubled like `'`.
pub fn ps_quote(value: &str) -> String {
    let mut out = String::with_capacity(value.len() + 2);
    out.push('\'');
    for c in value.chars() {
        if matches!(c, '\'' | '\u{2018}' | '\u{2019}' | '\u{201A}' | '\u{201B}') {
            out.push(c);
        }
        out.push(c);
    }
    out.push('\'');
    out
}

/// A remote POSIX path where a leading `~` expands on the worker.
pub fn sh_remote_path(path: &str) -> String {
    if path == "~" {
        return "\"$HOME\"".into();
    }
    if let Some(suffix) = path.strip_prefix("~/") {
        return format!("\"$HOME\"/{}", sh_quote(suffix));
    }
    sh_quote(path)
}

/// Python's `repr()` of a string, used in error messages.
pub fn repr(value: &str) -> String {
    let quote = if value.contains('\'') && !value.contains('"') {
        '"'
    } else {
        '\''
    };
    let mut out = String::with_capacity(value.len() + 2);
    out.push(quote);
    for c in value.chars() {
        match c {
            '\\' => out.push_str("\\\\"),
            '\n' => out.push_str("\\n"),
            '\r' => out.push_str("\\r"),
            '\t' => out.push_str("\\t"),
            c if c == quote => {
                out.push('\\');
                out.push(c);
            }
            c if (c as u32) < 0x20 || c as u32 == 0x7f => out.push_str(&format!("\\x{:02x}", c as u32)),
            c => out.push(c),
        }
    }
    out.push(quote);
    out
}

/// Python's `str()` of a JSON value.
pub fn py_str(value: &Value) -> String {
    match value {
        Value::String(s) => s.clone(),
        Value::Bool(true) => "True".into(),
        Value::Bool(false) => "False".into(),
        Value::Null => "None".into(),
        other => other.to_string(),
    }
}

/// Python's `bool()` of a JSON value.
pub fn truthy(value: &Value) -> bool {
    match value {
        Value::Bool(b) => *b,
        Value::Null => false,
        Value::Number(n) => n.as_f64().is_some_and(|f| f != 0.0),
        Value::String(s) => !s.is_empty(),
        Value::Array(a) => !a.is_empty(),
        Value::Object(o) => !o.is_empty(),
    }
}

/// `str.splitlines()`.
pub fn splitlines(text: &str) -> Vec<&str> {
    let mut lines = Vec::new();
    let mut start = 0;
    let mut chars = text.char_indices().peekable();
    while let Some((i, c)) = chars.next() {
        let breaks = matches!(
            c,
            '\n' | '\r' | '\x0b' | '\x0c' | '\x1c' | '\x1d' | '\x1e' | '\u{85}' | '\u{2028}' | '\u{2029}'
        );
        if !breaks {
            continue;
        }
        lines.push(&text[start..i]);
        let mut end = i + c.len_utf8();
        if c == '\r'
            && let Some(&(j, '\n')) = chars.peek()
        {
            chars.next();
            end = j + 1;
        }
        start = end;
    }
    if start < text.len() {
        lines.push(&text[start..]);
    }
    lines
}

/// Which path flavour a host uses.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum PathStyle {
    Posix,
    Windows,
}

/// One component of a Python `PurePosixPath`/`PureWindowsPath`, enough for
/// the inventory's checks: separators collapsed, `.` dropped, `..` kept.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct PurePath {
    pub style: PathStyle,
    /// Drive (`C:`) or UNC share (`\\server\share`) for Windows paths.
    pub drive: String,
    /// The path starts at a root separator.
    pub rooted: bool,
    pub parts: Vec<String>,
}

impl PurePath {
    pub fn posix(value: &str) -> Self {
        let rooted = value.starts_with('/');
        let parts = value
            .split('/')
            .filter(|p| !p.is_empty() && *p != ".")
            .map(str::to_string)
            .collect();
        Self {
            style: PathStyle::Posix,
            drive: String::new(),
            rooted,
            parts,
        }
    }

    pub fn windows(value: &str) -> Self {
        let normalized = value.replace('/', "\\");
        let mut rest = normalized.as_str();
        let mut drive = String::new();
        if let Some(unc) = rest.strip_prefix("\\\\") {
            let mut pieces = unc.splitn(3, '\\');
            let server = pieces.next().unwrap_or("");
            let share = pieces.next().unwrap_or("");
            if !server.is_empty() && !share.is_empty() {
                drive = format!("\\\\{server}\\{share}");
                rest = &rest[drive.len()..];
            }
        } else if rest.len() >= 2 && rest.as_bytes()[1] == b':' && rest.as_bytes()[0].is_ascii_alphabetic() {
            drive = rest[..2].to_string();
            rest = &rest[2..];
        }
        let rooted = rest.starts_with('\\') || drive.starts_with("\\\\");
        let parts = rest
            .split('\\')
            .filter(|p| !p.is_empty() && *p != ".")
            .map(str::to_string)
            .collect();
        Self {
            style: PathStyle::Windows,
            drive,
            rooted,
            parts,
        }
    }

    pub fn new(value: &str, style: PathStyle) -> Self {
        match style {
            PathStyle::Windows => Self::windows(value),
            PathStyle::Posix => Self::posix(value),
        }
    }

    fn separator(&self) -> &'static str {
        match self.style {
            PathStyle::Windows => "\\",
            PathStyle::Posix => "/",
        }
    }

    pub fn is_absolute(&self) -> bool {
        match self.style {
            PathStyle::Windows => !self.drive.is_empty() && self.rooted,
            PathStyle::Posix => self.rooted,
        }
    }

    /// Python's `.parts`: the anchor (if any) counts as the first part.
    pub fn all_parts(&self) -> Vec<String> {
        let mut out = Vec::new();
        let anchor = self.anchor();
        if !anchor.is_empty() {
            out.push(anchor);
        }
        out.extend(self.parts.iter().cloned());
        out
    }

    fn anchor(&self) -> String {
        let sep = self.separator();
        match (self.drive.is_empty(), self.rooted) {
            (true, true) => sep.into(),
            (true, false) => String::new(),
            (false, true) => format!("{}{sep}", self.drive),
            (false, false) => self.drive.clone(),
        }
    }

    pub fn join(&self, component: &str) -> String {
        let mut joined = self.clone();
        joined.parts.extend(Self::new(component, self.style).parts);
        joined.to_string()
    }
}

impl std::fmt::Display for PurePath {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        let sep = self.separator();
        let anchor = self.anchor();
        let body = self.parts.join(sep);
        if anchor.is_empty() && body.is_empty() {
            return f.write_str(".");
        }
        write!(f, "{anchor}{body}")
    }
}

#[cfg(test)]
mod tests {
    use proptest::prelude::*;

    use super::*;

    const PS_SINGLE_QUOTES: [char; 5] = ['\'', '\u{2018}', '\u{2019}', '\u{201A}', '\u{201B}'];
    const LINE_BREAKS: [&str; 11] = [
        "\n", "\r", "\r\n", "\x0b", "\x0c", "\x1c", "\x1d", "\x1e", "\u{85}", "\u{2028}", "\u{2029}",
    ];

    fn unquote_sh(quoted: &str) -> Option<String> {
        if !quoted.starts_with('\'') {
            return quoted
                .chars()
                .all(|c| c.is_ascii_alphanumeric() || "_@%+=:,./-".contains(c))
                .then(|| quoted.to_string());
        }
        let inner = quoted.strip_prefix('\'')?.strip_suffix('\'')?;
        let mut out = String::new();
        let mut rest = inner;
        while let Some(idx) = rest.find('\'') {
            out.push_str(&rest[..idx]);
            rest = rest[idx..].strip_prefix("'\"'\"'")?;
            out.push('\'');
        }
        out.push_str(rest);
        Some(out)
    }

    fn unquote_ps(quoted: &str) -> Option<String> {
        let inner = quoted.strip_prefix('\'')?.strip_suffix('\'')?;
        let mut chars = inner.chars();
        let mut out = String::new();
        while let Some(c) = chars.next() {
            if PS_SINGLE_QUOTES.contains(&c) && chars.next() != Some(c) {
                return None;
            }
            out.push(c);
        }
        Some(out)
    }

    proptest! {
        #![proptest_config(ProptestConfig::with_cases(300))]

        #[test]
        fn sh_quote_round_trips_and_never_leaves_unsafe_chars_unquoted(s in any::<String>()) {
            let quoted = sh_quote(&s);
            if s.is_empty() {
                prop_assert_eq!(&quoted, "''");
            }
            let safe = !s.is_empty() && s.chars().all(|c| c.is_ascii_alphanumeric() || "_@%+=:,./-".contains(c));
            if !safe {
                prop_assert!(quoted.starts_with('\'') && quoted.ends_with('\''), "unsafe value not quoted: {quoted}");
            }
            prop_assert_eq!(unquote_sh(&quoted), Some(s));
        }

        #[test]
        fn ps_quote_doubles_every_single_quote_terminator(
            parts in prop::collection::vec(
                prop_oneof![
                    any::<String>(),
                    prop::sample::select(vec!["'", "\u{2018}", "\u{2019}", "\u{201A}", "\u{201B}"]).prop_map(str::to_string),
                ],
                0..16,
            )
        ) {
            let s = parts.concat();
            let quoted = ps_quote(&s);
            prop_assert_eq!(unquote_ps(&quoted), Some(s));
        }

        #[test]
        fn sh_remote_path_expands_home_and_quotes_rest(s in any::<String>()) {
            let quoted = sh_remote_path(&s);
            if s == "~" {
                prop_assert_eq!(quoted, "\"$HOME\"");
            } else if let Some(suffix) = s.strip_prefix("~/") {
                prop_assert_eq!(quoted, format!("\"$HOME\"/{}", sh_quote(suffix)));
            } else {
                prop_assert_eq!(quoted, sh_quote(&s));
            }
        }

        #[test]
        fn splitlines_splits_all_python_breaks_with_crlf_atomic(
            chunks in prop::collection::vec("[^\\n\\r\\x0b\\x0c\\x1c\\x1d\\x1e\\u{85}\\u{2028}\\u{2029}]{1,8}", 0..12),
            breaks in prop::collection::vec(prop::sample::select(LINE_BREAKS.to_vec()), 1..12),
            trailing_break in any::<bool>(),
        ) {
            let mut text = String::new();
            for (idx, chunk) in chunks.iter().enumerate() {
                if idx > 0 {
                    text.push_str(breaks[(idx - 1) % breaks.len()]);
                }
                text.push_str(chunk);
            }
            if trailing_break && !chunks.is_empty() {
                text.push_str(breaks[0]);
            }
            let got = splitlines(&text);
            for line in &got {
                prop_assert!(
                    !line.chars().any(|c| matches!(
                        c,
                        '\n' | '\r' | '\x0b' | '\x0c' | '\x1c' | '\x1d' | '\x1e' | '\u{85}' | '\u{2028}' | '\u{2029}'
                    )),
                    "line kept break char: {line:?}"
                );
            }
            let expected: Vec<&str> = chunks.iter().map(String::as_str).collect();
            prop_assert_eq!(got, expected);
        }

        #[test]
        fn pure_path_posix_normalizes_idempotently(
            rooted in any::<bool>(),
            segments in prop::collection::vec(
                prop_oneof![
                    Just(String::new()),
                    Just(".".to_string()),
                    Just("..".to_string()),
                    "[a-zA-Z0-9._-]{1,8}",
                ],
                0..10,
            ),
        ) {
            let raw = format!("{}{}", if rooted { "/" } else { "" }, segments.join("/"));
            let path = PurePath::posix(&raw);
            prop_assert_eq!(path.is_absolute(), raw.starts_with('/'));
            prop_assert!(path.all_parts().iter().all(|part| !part.is_empty() && part != "."));
            if path.rooted || !path.parts.is_empty() {
                prop_assert_eq!(PurePath::posix(&path.to_string()), path);
            }
        }

        #[test]
        fn pure_path_windows_treats_slashes_equivalently_and_is_idempotent(
            prefix in prop_oneof![
                Just(String::new()),
                Just("C:".to_string()),
                Just("D:\\".to_string()),
                Just("\\\\srv\\share\\".to_string()),
                Just("\\".to_string()),
            ],
            segments in prop::collection::vec(
                prop_oneof![
                    Just(String::new()),
                    Just(".".to_string()),
                    Just("..".to_string()),
                    "[a-zA-Z0-9_-]{1,8}",
                ],
                0..8,
            ),
            seps in prop::collection::vec(prop_oneof![Just('/'), Just('\\')], 1..8),
        ) {
            let mut raw = prefix;
            for (idx, seg) in segments.iter().enumerate() {
                if idx > 0 {
                    raw.push(seps[(idx - 1) % seps.len()]);
                }
                raw.push_str(seg);
            }
            let mixed = PurePath::windows(&raw);
            let back = PurePath::windows(&raw.replace('/', "\\"));
            prop_assert_eq!(&mixed, &back);
            prop_assert_eq!(mixed.is_absolute(), !mixed.drive.is_empty() && mixed.rooted);
            prop_assert!(mixed.all_parts().iter().all(|part| !part.is_empty() && part != "."));
            if !mixed.drive.is_empty() || mixed.rooted || !mixed.parts.is_empty() {
                prop_assert_eq!(PurePath::windows(&mixed.to_string()), mixed);
            }
        }
    }

    #[test]
    fn powershell_quotes_block_typographic_quote_injection() {
        assert_eq!(
            ps_quote("x\u{2019}; Remove-Item C:\\ #"),
            "'x\u{2019}\u{2019}; Remove-Item C:\\ #'"
        );
    }

    #[test]
    fn repr_matches_python() {
        assert_eq!(repr("abc"), "'abc'");
        assert_eq!(repr("it's"), "\"it's\"");
        assert_eq!(repr("C:\\x"), "'C:\\\\x'");
    }
}
