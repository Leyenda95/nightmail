//! Tor bridges: so that a network that blocks Tor does not leave "connect without Tor" as the only
//! way out.
//!
//! - The user pastes bridge lines (as Tor Browser and bridges.torproject.org give them): plain bridges
//!   (`IP:port fingerprint`) and bridges behind a pluggable transport (`obfs4 …`, `webtunnel …`, `snowflake …`).
//!   Kept for the whole app (Tor is one for every profile) in `<app data>/tor/bridges.v1`, one per line.
//! - Plain bridges work with arti alone. A pluggable transport needs its program next to the app's executable, in
//!   [`PT_DIR`]: `lyrebird` (obfs4, webtunnel, meek) and `snowflake-client` (snowflake), as Tor Browser ships them.
//!   A line whose program is missing is kept but not used, and the UI says which program is missing.
//! - With at least one usable bridge, Tor connects only through bridges (never straight to the Tor network as well).
//!   A new list applies to the running Tor at once (arti reconfigures itself); if it refuses the change, the next
//!   time the app opens.

use std::path::{Path, PathBuf};
use std::str::FromStr;

use arti_client::config::pt::TransportConfigBuilder;
use arti_client::config::{BoolOrAuto, BridgeConfigBuilder, CfgPath, PtTransportName, TorClientConfigBuilder};
use serde::Serialize;
use ts_rs::TS;

/// File, in Tor's folder, with the user's bridge lines.
pub const BRIDGES_FILE: &str = "bridges.v1";
/// Folder next to the executable with the pluggable transport programs.
pub const PT_DIR: &str = "tor-pt";
/// Most lines kept (Tor Browser hands out 2 or 3 at a time).
pub const MAX_BRIDGES: usize = 30;
/// Longest line accepted (a snowflake line with its ICE servers is about 600 characters).
pub const MAX_LINE: usize = 2000;

/// The programs that provide each transport, as Tor Browser names them.
const PROGRAMS: &[(&str, &[&str])] =
    &[("lyrebird", &["obfs4", "webtunnel", "meek_lite", "obfs3", "scramblesuit"]), ("snowflake-client", &["snowflake"])];

/// What the UI is told about the bridges.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, TS)]
#[serde(rename_all = "camelCase")]
#[ts(export, export_to = "../../../desktop/src/bindings/")]
pub struct BridgesView {
    /// The saved lines (or, after a refused save, the ones given).
    pub lines: Vec<String>,
    /// Numbers (from 1) of the lines that are not bridges: nothing was saved.
    pub rejected: Vec<u32>,
    /// Transports used by the lines whose program is not next to the app: those lines are not used.
    pub missing_transports: Vec<String>,
    /// Whether Tor will connect through bridges (at least one usable line).
    pub active: bool,
    /// The running Tor did not take the new list: it applies the next time the app opens.
    pub next_start: bool,
}

/// The transport a bridge line goes through (`None`: a plain bridge), or `Err` if it is not a bridge line.
fn transport_of(line: &str) -> Result<Option<String>, ()> {
    let builder = BridgeConfigBuilder::from_str(line).map_err(|_| ())?;
    // Built to check it is whole (a fingerprint, an address…), not only parseable.
    builder.build().map_err(|_| ())?;
    Ok(builder.get_transport().filter(|t| !t.is_empty() && *t != "-").map(str::to_owned))
}

/// The lines of a text: trimmed, without blanks and `#` comments, and a leading `Bridge ` (torrc style) dropped.
pub fn lines_of(text: &str) -> Vec<String> {
    text.lines()
        .map(str::trim)
        .filter(|line| !line.is_empty() && !line.starts_with('#'))
        .map(|line| line.strip_prefix("Bridge ").or_else(|| line.strip_prefix("bridge ")).unwrap_or(line).trim())
        .map(str::to_owned)
        .collect()
}

/// Numbers (from 1) of the lines that are not bridge lines, too long, or past [`MAX_BRIDGES`].
pub fn rejected(lines: &[String]) -> Vec<u32> {
    lines
        .iter()
        .enumerate()
        .filter(|(i, line)| *i >= MAX_BRIDGES || line.len() > MAX_LINE || line.contains('\0') || transport_of(line).is_err())
        .map(|(i, _)| u32::try_from(i + 1).unwrap_or(u32::MAX))
        .collect()
}

/// The program for `transport` in `pt_dir`, if it is there.
fn program_for(transport: &str, pt_dir: &Path) -> Option<PathBuf> {
    let (name, _) = PROGRAMS.iter().find(|(_, transports)| transports.contains(&transport))?;
    let file = pt_dir.join(if cfg!(windows) { format!("{name}.exe") } else { (*name).to_owned() });
    file.is_file().then_some(file)
}

/// Where the transport programs are: [`PT_DIR`] next to the executable.
pub fn pt_dir() -> Option<PathBuf> {
    std::env::current_exe().ok()?.parent().map(|dir| dir.join(PT_DIR))
}

/// A usable bridge line, with its transport and that transport's program (`None`: a plain bridge).
type Usable = (String, Option<(String, PathBuf)>);

/// The usable lines (plain, or with their program present) and the transports missing a program.
fn usable(lines: &[String], pt_dir: Option<&Path>) -> (Vec<Usable>, Vec<String>) {
    let mut use_ = Vec::new();
    let mut missing: Vec<String> = Vec::new();
    for line in lines {
        match transport_of(line) {
            Ok(None) => use_.push((line.clone(), None)),
            Ok(Some(transport)) => match pt_dir.and_then(|dir| program_for(&transport, dir)) {
                Some(program) => use_.push((line.clone(), Some((transport, program)))),
                None if !missing.contains(&transport) => missing.push(transport),
                None => {}
            },
            Err(()) => {}
        }
    }
    (use_, missing)
}

/// The view of `lines` as they would be used here.
pub fn view(lines: Vec<String>, pt_dir: Option<&Path>) -> BridgesView {
    let (use_, missing_transports) = usable(&lines, pt_dir);
    BridgesView { lines, rejected: Vec::new(), missing_transports, active: !use_.is_empty(), next_start: false }
}

/// The saved lines (none if the file is missing or unreadable).
pub fn load(tor_dir: &Path) -> Vec<String> {
    let mut text = String::new();
    let read = crate::fsutil::open_private_file(&tor_dir.join(BRIDGES_FILE))
        .and_then(|file| std::io::Read::read_to_string(&mut std::io::Read::take(file, 256 * 1024), &mut text));
    if read.is_err() {
        return Vec::new();
    }
    let mut lines = lines_of(&text);
    lines.truncate(MAX_BRIDGES);
    lines
}

/// Saves `lines` (already checked with [`rejected`]); an empty list removes the file.
pub fn save(tor_dir: &Path, lines: &[String]) -> std::io::Result<()> {
    crate::fsutil::ensure_private_dir(tor_dir)?;
    let path = tor_dir.join(BRIDGES_FILE);
    if lines.is_empty() {
        return match std::fs::remove_file(&path) {
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => Ok(()),
            other => other,
        };
    }
    let temporary = tor_dir.join(format!("{BRIDGES_FILE}.{}.tmp", hex::encode(crate::crypto::random_bytes::<8>())));
    let written = (|| {
        crate::fsutil::ensure_private_file(&temporary)?;
        let mut text = lines.join("\n");
        text.push('\n');
        std::fs::write(&temporary, text)?;
        std::fs::rename(&temporary, &path)
    })();
    if written.is_err() {
        let _ = std::fs::remove_file(&temporary);
    }
    written
}

/// Puts the usable bridges of `lines` into arti's configuration: with at least one, bridges only.
pub fn configure(builder: &mut TorClientConfigBuilder, lines: &[String], pt_dir: Option<&Path>) -> Result<(), String> {
    let (use_, _) = usable(lines, pt_dir);
    if use_.is_empty() {
        return Ok(());
    }
    let bridges = builder.bridges();
    bridges.enabled(BoolOrAuto::Explicit(true));
    let mut programs: Vec<(PathBuf, Vec<String>)> = Vec::new();
    for (line, transport) in use_ {
        let bridge = BridgeConfigBuilder::from_str(&line).map_err(|e| format!("bridge: {e}"))?;
        bridges.bridges().push(bridge);
        if let Some((transport, program)) = transport {
            match programs.iter_mut().find(|(p, _)| *p == program) {
                Some((_, transports)) if !transports.contains(&transport) => transports.push(transport),
                Some(_) => {}
                None => programs.push((program, vec![transport])),
            }
        }
    }
    for (program, transports) in programs {
        let names = transports
            .iter()
            .map(|t| PtTransportName::from_str(t).map_err(|e| format!("transport {t}: {e}")))
            .collect::<Result<Vec<_>, _>>()?;
        let mut transport = TransportConfigBuilder::default();
        transport.protocols(names).path(CfgPath::new_literal(program)).run_on_startup(false);
        bridges.transports().push(transport);
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    const PLAIN: &str = "192.0.2.83:80 0bac39417268b96b9f514ef763fa6fba1a788956";
    const OBFS4: &str = "obfs4 192.0.2.84:443 0bac39417268b69b9f514e7f63fa6fba1a788958 \
                         cert=dGhpcyBpcyBhIGZha2UgY2VydGlmaWNhdGUgZm9yIHRlc3RzIQAAAAAAAAAAAAA iat-mode=0";

    fn strings(lines: &[&str]) -> Vec<String> {
        lines.iter().map(|s| (*s).to_owned()).collect()
    }

    #[test]
    fn pasted_text_becomes_bridge_lines() {
        let text = format!("\n# from bridges.torproject.org\nBridge {PLAIN}\n  {OBFS4}  \n\n");
        assert_eq!(lines_of(&text), strings(&[PLAIN, OBFS4]));
    }

    #[test]
    fn only_bridge_lines_are_accepted() {
        assert!(rejected(&strings(&[PLAIN, OBFS4])).is_empty());
        let bad = strings(&[PLAIN, "hello world", "192.0.2.1", &"a".repeat(MAX_LINE + 1)]);
        assert_eq!(rejected(&bad), [2, 3, 4]);
        let many: Vec<String> = (0..=MAX_BRIDGES).map(|_| PLAIN.to_owned()).collect();
        assert_eq!(rejected(&many), [u32::try_from(MAX_BRIDGES + 1).unwrap()], "past the cap");
    }

    #[test]
    fn a_transport_without_its_program_is_named_and_left_out() {
        let dir = tempfile::tempdir().unwrap();
        let view_ = view(strings(&[PLAIN, OBFS4]), Some(dir.path()));
        assert_eq!(view_.missing_transports, ["obfs4"]);
        assert!(view_.active, "the plain bridge still works");
        let only_obfs4 = view(strings(&[OBFS4]), Some(dir.path()));
        assert!(!only_obfs4.active);
        // With lyrebird there, obfs4 is used.
        let program = dir.path().join(if cfg!(windows) { "lyrebird.exe" } else { "lyrebird" });
        std::fs::write(&program, b"").unwrap();
        let with = view(strings(&[OBFS4]), Some(dir.path()));
        assert!(with.active && with.missing_transports.is_empty());
    }

    #[test]
    fn arti_takes_the_usable_bridges_and_only_them() {
        let dir = tempfile::tempdir().unwrap();
        let mut builder = TorClientConfigBuilder::from_directories(dir.path().join("s"), dir.path().join("c"));
        configure(&mut builder, &strings(&[PLAIN, OBFS4]), Some(dir.path())).unwrap();
        assert_eq!(builder.bridges().bridges().len(), 1, "obfs4 has no program here");
        builder.build().expect("a valid configuration");
        // With the program, both go in, and a transport for obfs4.
        std::fs::write(dir.path().join(if cfg!(windows) { "lyrebird.exe" } else { "lyrebird" }), b"").unwrap();
        let mut builder = TorClientConfigBuilder::from_directories(dir.path().join("s"), dir.path().join("c"));
        configure(&mut builder, &strings(&[PLAIN, OBFS4]), Some(dir.path())).unwrap();
        assert_eq!(builder.bridges().bridges().len(), 2);
        builder.build().expect("a valid configuration with a transport");
        // No bridges: arti's own configuration, untouched.
        let mut plain = TorClientConfigBuilder::from_directories(dir.path().join("s"), dir.path().join("c"));
        configure(&mut plain, &[], Some(dir.path())).unwrap();
        assert!(plain.bridges().bridges().is_empty());
    }

    #[test]
    fn saved_lines_come_back_and_an_empty_list_removes_the_file() {
        let dir = tempfile::tempdir().unwrap();
        let tor = dir.path().join("tor");
        assert!(load(&tor).is_empty());
        save(&tor, &strings(&[PLAIN, OBFS4])).unwrap();
        assert_eq!(load(&tor), strings(&[PLAIN, OBFS4]));
        save(&tor, &[]).unwrap();
        assert!(!tor.join(BRIDGES_FILE).exists());
        assert!(load(&tor).is_empty());
    }
}
