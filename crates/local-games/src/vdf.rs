//! Valve's key-value text format, as used by `libraryfolders.vdf` and
//! `appmanifest_*.acf`.
//!
//! Written here rather than taken as a dependency because the requirement is
//! small and completely fixed: quoted keys, quoted values, braces for nesting,
//! and nothing else. Steam has written these files the same way for as long as
//! the format has existed.
//!
//! ```text
//! "AppState"
//! {
//!     "appid"    "250820"
//!     "name"     "SteamVR"
//!     "apps"
//!     {
//!         "228980"  "171517476"
//!     }
//! }
//! ```

use std::collections::BTreeMap;

/// A parsed node: either a value or a nested block.
#[derive(Debug, Clone, PartialEq)]
pub enum Value {
    String(String),
    Block(BTreeMap<String, Value>),
}

impl Value {
    /// The string at `key`, if this is a block holding one.
    pub fn get_str(&self, key: &str) -> Option<&str> {
        match self {
            Value::Block(map) => match map.get(key) {
                Some(Value::String(value)) => Some(value),
                _ => None,
            },
            Value::String(_) => None,
        }
    }

    /// The nested block at `key`.
    pub fn get_block(&self, key: &str) -> Option<&Value> {
        match self {
            Value::Block(map) => match map.get(key) {
                found @ Some(Value::Block(_)) => found,
                _ => None,
            },
            Value::String(_) => None,
        }
    }

    /// The entries of this block, in key order.
    pub fn entries(&self) -> impl Iterator<Item = (&String, &Value)> {
        match self {
            Value::Block(map) => map.iter(),
            // An empty iterator of the same type, so callers need no branch.
            Value::String(_) => EMPTY.iter(),
        }
    }
}

static EMPTY: std::sync::LazyLock<BTreeMap<String, Value>> =
    std::sync::LazyLock::new(BTreeMap::new);

/// Parses a whole file into its top-level block.
///
/// Malformed input yields whatever was understood up to that point rather than
/// an error: these files are written by Steam and read by everyone, and a
/// half-read manifest still names the game.
pub fn parse(text: &str) -> Value {
    let mut chars = text.chars().peekable();
    let mut root = BTreeMap::new();

    while let Some(key) = next_token(&mut chars) {
        let value = parse_value(&mut chars);
        root.insert(key, value);
    }

    // A file whose whole content is one named block — every `.acf` — is more
    // useful unwrapped, so a caller asks for `appid` rather than
    // `AppState.appid`.
    if root.len() == 1 {
        if let Some((_, inner @ Value::Block(_))) = root.iter().next() {
            return inner.clone();
        }
    }
    Value::Block(root)
}

fn parse_value(chars: &mut std::iter::Peekable<std::str::Chars<'_>>) -> Value {
    skip_whitespace_and_comments(chars);
    if chars.peek() == Some(&'{') {
        chars.next();
        let mut map = BTreeMap::new();
        loop {
            skip_whitespace_and_comments(chars);
            match chars.peek() {
                Some('}') => {
                    chars.next();
                    break;
                }
                None => break,
                _ => {}
            }
            let Some(key) = next_token(chars) else { break };
            let value = parse_value(chars);
            map.insert(key, value);
        }
        Value::Block(map)
    } else {
        Value::String(next_token(chars).unwrap_or_default())
    }
}

/// The next quoted token, or an unquoted run for the rare file that omits
/// quotes.
fn next_token(chars: &mut std::iter::Peekable<std::str::Chars<'_>>) -> Option<String> {
    skip_whitespace_and_comments(chars);
    match chars.peek()? {
        '"' => {
            chars.next();
            let mut out = String::new();
            while let Some(ch) = chars.next() {
                match ch {
                    '"' => break,
                    // Paths are written with doubled backslashes.
                    '\\' => {
                        if let Some(escaped) = chars.next() {
                            out.push(escaped);
                        }
                    }
                    _ => out.push(ch),
                }
            }
            Some(out)
        }
        '{' | '}' => None,
        _ => {
            let mut out = String::new();
            while let Some(ch) = chars.peek() {
                if ch.is_whitespace() || *ch == '{' || *ch == '}' || *ch == '"' {
                    break;
                }
                out.push(*ch);
                chars.next();
            }
            (!out.is_empty()).then_some(out)
        }
    }
}

fn skip_whitespace_and_comments(chars: &mut std::iter::Peekable<std::str::Chars<'_>>) {
    loop {
        while chars.peek().is_some_and(|c| c.is_whitespace()) {
            chars.next();
        }
        // `//` to end of line.
        if chars.peek() == Some(&'/') {
            let mut lookahead = chars.clone();
            lookahead.next();
            if lookahead.peek() == Some(&'/') {
                for ch in chars.by_ref() {
                    if ch == '\n' {
                        break;
                    }
                }
                continue;
            }
        }
        break;
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// The exact shape of a real `appmanifest_*.acf`, including the doubled
    /// backslashes Steam writes into paths.
    #[test]
    fn an_app_manifest_parses_to_its_fields() {
        let parsed = parse(
            r#""AppState"
{
	"appid"		"250820"
	"LauncherPath"		"C:\\Program Files (x86)\\Steam\\steam.exe"
	"name"		"SteamVR"
	"installdir"		"SteamVR"
	"SizeOnDisk"		"5796124569"
}"#,
        );
        assert_eq!(parsed.get_str("appid"), Some("250820"));
        assert_eq!(parsed.get_str("name"), Some("SteamVR"));
        assert_eq!(parsed.get_str("installdir"), Some("SteamVR"));
        assert_eq!(parsed.get_str("SizeOnDisk"), Some("5796124569"));
        assert_eq!(
            parsed.get_str("LauncherPath"),
            Some(r"C:\Program Files (x86)\Steam\steam.exe")
        );
    }

    /// `libraryfolders.vdf` nests a block per library, each with its own path.
    #[test]
    fn library_folders_yields_every_library_path() {
        let parsed = parse(
            r#""libraryfolders"
{
	"0"
	{
		"path"		"C:\\Program Files (x86)\\Steam"
		"apps"
		{
			"228980"		"171517476"
		}
	}
	"1"
	{
		"path"		"D:\\SteamLibrary"
	}
}"#,
        );
        let paths: Vec<&str> = parsed
            .entries()
            .filter_map(|(_, value)| value.get_str("path"))
            .collect();
        assert!(paths.contains(&r"C:\Program Files (x86)\Steam"));
        assert!(paths.contains(&r"D:\SteamLibrary"));
    }

    #[test]
    fn nested_blocks_are_reachable() {
        let parsed = parse(r#""root" { "a" { "b" "c" } }"#);
        assert_eq!(
            parsed.get_block("a").and_then(|block| block.get_str("b")),
            Some("c")
        );
    }

    /// A truncated file must not panic — it yields what it understood.
    #[test]
    fn a_truncated_file_yields_what_it_could_read() {
        let parsed = parse(r#""AppState" { "appid" "1" "name""#);
        assert_eq!(parsed.get_str("appid"), Some("1"));
    }

    #[test]
    fn comments_are_ignored() {
        let parsed = parse("\"root\" {\n // a comment\n \"a\" \"b\"\n}");
        assert_eq!(parsed.get_str("a"), Some("b"));
    }
}
