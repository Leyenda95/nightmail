//! The app's Blockfrost project key in a `.env` file. Shared by `build.rs`, which reads the file at build time and
//! embeds the key, and by the core (`crate::blockfrost`), which checks keys the same way. Std only: the build script
//! compiles this file too. Nothing here ever puts the value in an error.
// The core uses only `is_project_id`; the file reading is build.rs's, and it is tested in the core.
#![cfg_attr(not(test), allow(dead_code, reason = "the file reading is used by build.rs"))]

use std::fmt;

/// The variable holding the key. Never the server's `BLOCKFROST_PROJECT_ID` (`apps/server/src/config.ts`): the app has
/// a Blockfrost project of its own, since whatever goes into a published executable is public, and someone draining
/// the app's quota must not take the server down with it.
pub const VARIABLE: &str = "NIGHTMAIL_APP_BLOCKFROST_PROJECT_ID";

/// A Blockfrost project id: 16 to 64 ASCII letters and digits, nothing else, as the sidecar checks too.
pub fn is_project_id(text: &str) -> bool {
    (16..=64).contains(&text.len()) && text.bytes().all(|b| b.is_ascii_alphanumeric())
}

/// Why a key file was refused. Never carries the value.
#[derive(Debug, PartialEq, Eq)]
pub enum KeyFileError {
    /// The line (from 1) holds something that is not a project id.
    NotAProjectId { line: usize },
}

impl fmt::Display for KeyFileError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::NotAProjectId { line } => {
                write!(f, "line {line}: {VARIABLE} is not a Blockfrost project id (letters and digits only, 16 to 64)")
            }
        }
    }
}

/// The key in the text of a `.env` file, read as Node's `parseEnv` reads it for the server: `NAME=value` lines,
/// optionally after `export`, the value optionally quoted, `#` starting a comment, and the last line winning.
/// `Ok(None)` if the variable is absent or empty (the `.env.example` template leaves it empty).
pub fn key_from_env_file(text: &str) -> Result<Option<&str>, KeyFileError> {
    let mut found = None;
    for (index, raw) in text.lines().enumerate() {
        let line = raw.trim();
        let line = line.strip_prefix("export ").map_or(line, str::trim_start);
        let Some((name, value)) = line.split_once('=') else { continue };
        if name.trim_end() != VARIABLE {
            continue;
        }
        found = Some((index + 1, unquote(value.trim())));
    }
    match found {
        None | Some((_, "")) => Ok(None),
        Some((_, value)) if is_project_id(value) => Ok(Some(value)),
        Some((line, _)) => Err(KeyFileError::NotAProjectId { line }),
    }
}

/// A quoted value up to its closing quote (a comment may follow it); an unquoted one up to its comment.
fn unquote(value: &str) -> &str {
    for quote in ['"', '\'', '`'] {
        if let Some((inner, _)) = value.strip_prefix(quote).and_then(|rest| rest.split_once(quote)) {
            return inner;
        }
    }
    value.split('#').next().unwrap_or_default().trim_end()
}
