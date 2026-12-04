//! Keeps the Blockfrost project key out of every log line and every message the UI may show.
//!
//! The sidecar puts the key inside the indexer and node URLs (`?project_id=`), and errors from libraries often quote
//! the full URL. The sidecar already redacts all its output; the core redacts again at its own boundaries: text that
//! arrives from the sidecar (`rpc`: error messages, error `data`, notifications; `supervisor`: stderr) and the log
//! itself ([`log_format`], for every line written to the console or the log file).

use std::borrow::Cow;
use std::sync::Mutex;

use zeroize::Zeroizing;

const MASK: &str = "***";
const PARAM: &str = "project_id";

/// Secrets to remove wherever they appear (every [`crate::blockfrost::ProjectKey`] the core holds).
static SECRETS: Mutex<Vec<Zeroizing<String>>> = Mutex::new(Vec::new());

/// From now on [`redact`] removes `secret` wherever it appears.
pub fn register(secret: &str) {
    if secret.is_empty() {
        return;
    }
    let mut secrets = SECRETS.lock().unwrap_or_else(|e| e.into_inner());
    if !secrets.iter().any(|s| s.as_str() == secret) {
        secrets.push(Zeroizing::new(secret.to_owned()));
    }
}

/// Characters a `project_id` value may run over (a URL value, or an already masked one).
fn value_byte(b: u8) -> bool {
    b.is_ascii_alphanumeric() || matches!(b, b'%' | b'.' | b'_' | b'~' | b'*' | b'-')
}

/// `text` with every `project_id=<value>` (also `project_id%3D`, any case) masked.
fn mask_params(text: &str) -> Cow<'_, str> {
    let lower = text.to_ascii_lowercase(); // same byte offsets as `text`
    if !lower.contains(PARAM) {
        return Cow::Borrowed(text);
    }
    let bytes = text.as_bytes();
    let mut out = String::with_capacity(text.len());
    let mut copied = 0;
    let mut from = 0;
    while let Some(found) = lower[from..].find(PARAM) {
        let name_end = from + found + PARAM.len();
        let separator = [("=", 1), ("%3d", 3)].into_iter().find(|(sep, _)| lower[name_end..].starts_with(sep));
        let Some((_, len)) = separator else {
            from = name_end;
            continue;
        };
        let value_start = name_end + len;
        let mut value_end = value_start;
        while value_end < bytes.len() && value_byte(bytes[value_end]) {
            value_end += 1;
        }
        out.push_str(&text[copied..value_start]);
        out.push_str(MASK);
        copied = value_end;
        from = value_end;
    }
    out.push_str(&text[copied..]);
    Cow::Owned(out)
}

/// `text` without any registered secret nor any `project_id` value. Borrowed when there is nothing to hide.
pub fn redact(text: &str) -> Cow<'_, str> {
    let mut out = mask_params(text);
    let secrets = SECRETS.lock().unwrap_or_else(|e| e.into_inner());
    for secret in secrets.iter() {
        if let Some(clean) = mask_ignoring_case(&out, secret) {
            out = Cow::Owned(clean);
        }
    }
    out
}

/// `text` with every occurrence of `secret`, in any case, masked; `None` if there is none.
fn mask_ignoring_case(text: &str, secret: &str) -> Option<String> {
    let lower = text.to_ascii_lowercase(); // same byte offsets as `text`
    let needle = secret.to_ascii_lowercase();
    let mut found = lower.match_indices(needle.as_str()).peekable();
    found.peek()?;
    let mut out = String::with_capacity(text.len());
    let mut copied = 0;
    for (start, _) in found {
        out.push_str(&text[copied..start]);
        out.push_str(MASK);
        copied = start + needle.len();
    }
    out.push_str(&text[copied..]);
    Some(out)
}

/// Every string inside `value`, redacted in place: values and object keys alike.
pub fn redact_value(value: &mut serde_json::Value) {
    use serde_json::Value;
    match value {
        Value::String(s) => {
            if let Cow::Owned(clean) = redact(s) {
                *s = clean;
            }
        }
        Value::Array(items) => items.iter_mut().for_each(redact_value),
        Value::Object(map) => {
            *map = std::mem::take(map)
                .into_iter()
                .map(|(key, mut item)| {
                    redact_value(&mut item);
                    (redact(&key).into_owned(), item)
                })
                .collect();
        }
        _ => {}
    }
}

/// Log format (the plugin's default one, `[date][time][target][LEVEL] message`, in UTC) with the message redacted.
pub fn log_format(out: tauri_plugin_log::fern::FormatCallback, message: &std::fmt::Arguments, record: &log::Record) {
    let now = tauri_plugin_log::TimezoneStrategy::UseUtc.get_now();
    let message = message.to_string();
    out.finish(format_args!(
        "[{:04}-{:02}-{:02}][{:02}:{:02}:{:02}][{}][{}] {}",
        now.year(),
        u8::from(now.month()),
        now.day(),
        now.hour(),
        now.minute(),
        now.second(),
        record.target(),
        record.level(),
        redact(&message)
    ));
}

#[cfg(test)]
mod tests {
    use super::*;
    use log::Log;
    use std::sync::Arc;

    /// Fake key (the shape of a Blockfrost project id).
    const KEY: &str = "preprodFAKEfakeFAKEfake0123456789abcd";

    /// Library-style messages quoting the authenticated URLs.
    fn samples() -> Vec<String> {
        vec![
            format!("error sending request for url (https://midnight-preprod.blockfrost.io/api/v0?project_id={KEY}): connection refused"),
            format!("TypeError: fetch failed\n  [cause]: Error: getaddrinfo ENOTFOUND wss://rpc.midnight-preprod.blockfrost.io/?project_id={KEY}&x=1"),
            format!("{{\"url\":\"https://x.blockfrost.io/api/v0?PROJECT_ID={KEY}\"}}"),
            format!("encoded https%3A%2F%2Fx.blockfrost.io%3Fproject_id%3D{KEY}"),
            format!("headers: {{ project_id: '{KEY}' }}"),
            format!("bare {KEY} in a message"),
        ]
    }

    #[test]
    fn the_key_and_any_project_id_value_disappear() {
        register(KEY);
        for sample in samples() {
            let clean = redact(&sample);
            assert!(!clean.contains(KEY) && !clean.contains(&KEY[..20]), "{clean}");
        }
        // A key the core never saw is still masked when it is a `project_id` value; the rest stays.
        let other = "https://x.blockfrost.io/api/v0?project_id=other0000000000000&y=2 project_identity";
        assert_eq!(redact(other), "https://x.blockfrost.io/api/v0?project_id=***&y=2 project_identity");
        assert_eq!(redact(&redact(other)), redact(other), "idempotent");
        assert!(matches!(redact("nothing secret here"), Cow::Borrowed(_)));
        // The registered key in another case (a library that upper- or lower-cases a URL or a header).
        for shown in [KEY.to_ascii_uppercase(), KEY.to_ascii_lowercase()] {
            assert_eq!(redact(&format!("x {shown} y")), "x *** y");
        }
    }

    /// The vectors shared with the TypeScript redactor (`packages/midnight/src/redact.ts`, server and sidecar).
    #[test]
    fn shared_vectors_give_the_expected_text() {
        let path = format!("{}/../../../packages/test-vectors/redact/redact.json", env!("CARGO_MANIFEST_DIR"));
        let v: serde_json::Value = serde_json::from_str(&std::fs::read_to_string(path).unwrap()).unwrap();
        for secret in v["secrets"].as_array().unwrap() {
            register(secret.as_str().unwrap());
        }
        let cases = v["cases"].as_array().unwrap();
        assert!(!cases.is_empty());
        for case in cases {
            let (name, expected) = (case["name"].as_str().unwrap(), case["expected"].as_str().unwrap());
            assert_eq!(redact(case["input"].as_str().unwrap()), expected, "{name}");
            assert_eq!(redact(expected), expected, "idempotent: {name}");
        }
    }

    #[test]
    fn json_values_are_redacted_everywhere() {
        register(KEY);
        let mut value = serde_json::json!({"a": [format!("x {KEY}"), 3], "b": {"c": format!("?project_id={KEY}")}, KEY: 1});
        redact_value(&mut value);
        assert!(!value.to_string().contains(KEY), "{value}");
    }

    #[test]
    fn the_log_never_writes_the_key() {
        register(KEY);
        let lines = Arc::new(Mutex::new(Vec::<String>::new()));
        let sink = lines.clone();
        let (_, logger) = tauri_plugin_log::fern::Dispatch::new()
            .format(log_format)
            .chain(tauri_plugin_log::fern::Output::call(move |record| sink.lock().unwrap().push(record.args().to_string())))
            .into_log();
        for sample in samples() {
            logger.log(&log::Record::builder().args(format_args!("[sidecar stderr] {sample}")).level(log::Level::Info).target("t").build());
        }
        let lines = lines.lock().unwrap();
        assert_eq!(lines.len(), samples().len());
        for line in lines.iter() {
            assert!(!line.contains(KEY), "{line}");
            assert!(line.contains("[t][INFO] [sidecar stderr]"), "{line}");
        }
    }
}
