//! Typed, allow-listed bridge to the `opencode-master` (`ocm`) CLI.
//!
//! The app never exposes raw secret values. Commands are executed directly
//! (no shell), classified before execution, and stdout/stderr are redacted.
//! `ocm secrets reveal` and literal value flags are denied outright.

use regex::Regex;
use serde::{Deserialize, Serialize};
use std::io::Read;
use std::path::{Path, PathBuf};
use std::process::Command;
use std::sync::{Mutex, OnceLock};
use std::time::{Duration, Instant};
use thiserror::Error;

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum OcmAccess {
    Allow,
    RequiresApproval,
    Denied(String),
}

#[derive(Debug, Error, PartialEq, Eq)]
pub enum OcmError {
    #[error("command denied by MultiDive OCM policy: {0}")]
    Denied(String),
    #[error("command requires explicit approval: {0}")]
    ApprovalRequired(String),
    #[error("failed to start opencode-master CLI: {0}")]
    Spawn(String),
    #[error("failed to read CLI output: {0}")]
    Io(String),
}

/// Commands that only read state and are safe to run for status/diagnostics.
const READ_ONLY_COMMANDS: &[&str] = &[
    "version",
    "doctor",
    "list",
    "models",
    "tools",
    "detect",
    "demo",
    "memory",
    "sessions",
    "instincts",
    "agentshield",
    "canvas",
];

/// Read-only subcommands allowed without approval for mixed commands.
const SAFE_READ_SUBCOMMANDS: &[&str] = &[
    "list", "show", "status", "inspect", "current", "doctor", "detect", "help", "version",
];

/// Flags that are safe on read-only mixed commands.
const SAFE_READ_FLAGS: &[&str] = &[
    "--json",
    "--all",
    "--verbose",
    "-v",
    "--help",
    "-h",
    "--version",
];

/// Classify `ocm <args...>` before execution.
pub fn classify_args(args: &[String]) -> OcmAccess {
    let lowered: Vec<String> = args.iter().map(|a| a.trim().to_ascii_lowercase()).collect();
    let Some(command) = lowered.first().map(String::as_str) else {
        return OcmAccess::Denied("empty command".to_string());
    };
    if command.is_empty() || command.starts_with('-') {
        return OcmAccess::Denied("missing subcommand".to_string());
    }

    if lowered
        .iter()
        .any(|arg| arg == "reveal" || arg.starts_with("--reveal") || arg.starts_with("--value"))
    {
        return OcmAccess::Denied(
            "secret reveal/value flags are not exposed to the app".to_string(),
        );
    }

    if command == "secrets" {
        let Some(sub) = lowered.get(1) else {
            return OcmAccess::Denied("secrets requires a subcommand".to_string());
        };
        return match sub.as_str() {
            "list" | "show" => {
                if lowered[2..]
                    .iter()
                    .all(|arg| SAFE_READ_FLAGS.contains(&arg.as_str()))
                {
                    OcmAccess::Allow
                } else {
                    OcmAccess::RequiresApproval
                }
            }
            "exec" | "add" | "update" | "remove" => OcmAccess::RequiresApproval,
            _ => OcmAccess::Denied(format!("unsupported secrets subcommand: {sub}")),
        };
    }

    if matches!(command, "rules" | "skills" | "mcp" | "worktree") {
        // Bare command prints help/usage; any explicit subcommand must be on
        // the read-only allow-list and trailing flags must be read-only too.
        // Unknown subcommands/flags fail closed to RequiresApproval.
        let rest = &lowered[1..];
        if rest.is_empty() {
            return OcmAccess::Allow;
        }
        let first_safe = SAFE_READ_SUBCOMMANDS.contains(&rest[0].as_str());
        let trailing_safe = rest[1..]
            .iter()
            .all(|arg| SAFE_READ_FLAGS.contains(&arg.as_str()));
        if first_safe && trailing_safe {
            return OcmAccess::Allow;
        }
        return OcmAccess::RequiresApproval;
    }

    if READ_ONLY_COMMANDS.contains(&command) {
        let rest = &lowered[1..];
        if rest
            .iter()
            .all(|arg| SAFE_READ_FLAGS.contains(&arg.as_str()))
        {
            return OcmAccess::Allow;
        }
        return OcmAccess::RequiresApproval;
    }

    OcmAccess::Denied(format!("command `{command}` is not in the allow-list"))
}

/// Redact likely secrets from CLI output before it reaches logs or the UI.
pub fn redact_sensitive(input: &str) -> String {
    static JSON_FIELDS: OnceLock<Regex> = OnceLock::new();
    static ENV_ASSIGNMENTS: OnceLock<Regex> = OnceLock::new();
    static BEARER: OnceLock<Regex> = OnceLock::new();
    static SK_KEYS: OnceLock<Regex> = OnceLock::new();
    static GITHUB_TOKENS: OnceLock<Regex> = OnceLock::new();

    let json_fields = JSON_FIELDS.get_or_init(|| {
        Regex::new(r#"(?i)"(api[_-]?key|token|secret|password|authorization|credential|private[_-]?key)"\s*:\s*"[^"]*""#)
            .expect("valid regex")
    });
    let env_assignments = ENV_ASSIGNMENTS.get_or_init(|| {
        Regex::new(r#"(?i)\b([A-Z0-9_]*(?:KEY|TOKEN|SECRET|PASSWORD|PASSWD|CREDENTIAL)[A-Z0-9_]*)\s*[=:]\s*("[^"]*"|'[^']*'|[^\s,;]+)"#)
            .expect("valid regex")
    });
    let bearer = BEARER
        .get_or_init(|| Regex::new(r"(?i)\bBearer\s+[A-Za-z0-9._~+/=-]{8,}").expect("valid regex"));
    let sk_keys =
        SK_KEYS.get_or_init(|| Regex::new(r"\bsk-[A-Za-z0-9_-]{8,}").expect("valid regex"));
    let github_tokens = GITHUB_TOKENS.get_or_init(|| {
        Regex::new(r"\b(?:gh[pousr]|github_pat)_[A-Za-z0-9_]{8,}").expect("valid regex")
    });

    let text = json_fields
        .replace_all(input, |caps: &regex::Captures| {
            format!("\"{}\":\"***\"", &caps[1])
        })
        .into_owned();
    let text = env_assignments
        .replace_all(&text, |caps: &regex::Captures| format!("{}=***", &caps[1]))
        .into_owned();
    let text = bearer.replace_all(&text, "Bearer ***").into_owned();
    let text = sk_keys.replace_all(&text, "sk-***").into_owned();
    github_tokens.replace_all(&text, "***").into_owned()
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct OcmOutput {
    pub access: OcmAccess,
    pub success: bool,
    pub exit_code: Option<i32>,
    pub stdout: String,
    pub stderr: String,
}

/// Result of resolving an external CLI program (OpenCode, OCM, npm).
///
/// `program` is always usable as a `Command` argument (it may be the bare
/// fallback name); `found` is true only when an existing executable file was
/// located via an environment override, PATH scan or the npm global prefix.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ProgramResolution {
    pub program: PathBuf,
    pub found: bool,
}

pub const OPENCODE_PROGRAM_NAMES: &[&str] = &[
    "opencode.exe",
    "opencode.cmd",
    "opencode.bat",
    "opencode",
    "opencode-cli.exe",
    "opencode-cli.cmd",
    "opencode-cli",
];
/// Bundled CLI file names shipped inside an OpenCode Desktop version directory.
pub const OPENCODE_DESKTOP_CLI_NAMES: &[&str] = &["opencode-cli.exe", "opencode-cli"];
pub const OCM_PROGRAM_NAMES: &[&str] = &["ocm.exe", "ocm.cmd", "ocm.bat", "ocm"];

const OCM_MANIFEST_FILE: &str = ".ocm-manifest.json";
const OCM_PLUGIN_MARKER: &str = "opencode-master";
/// Bounded prefix read from `.ocm-manifest.json` (the marker is near the top).
const OCM_MANIFEST_MAX_BYTES: u64 = 8 * 1024;
/// OpenCode config files larger than this are skipped during plugin detection.
const OCM_CONFIG_MAX_BYTES: u64 = 2 * 1024 * 1024;
pub const NPM_PROGRAM_NAMES_WINDOWS: &[&str] = &["npm.cmd", "npm.exe", "npm.bat", "npm"];
pub const NPM_PROGRAM_NAMES_UNIX: &[&str] = &["npm"];

const NPM_PREFIX_TIMEOUT_MS: u64 = 5_000;
const NPM_PREFIX_MAX_OUTPUT_BYTES: usize = 64 * 1024;
const MAX_PREFIX_CHARS: usize = 1024;

fn env_override_value(keys: &[&str]) -> Option<String> {
    for key in keys {
        if let Ok(value) = std::env::var(key) {
            let trimmed = value.trim();
            if !trimmed.is_empty() {
                return Some(trimmed.to_string());
            }
        }
    }
    None
}

fn find_program_in_dirs(dirs: &[PathBuf], names: &[&str]) -> Option<PathBuf> {
    for dir in dirs {
        if dir.as_os_str().is_empty() {
            continue;
        }
        for name in names {
            let candidate = dir.join(name);
            if candidate.is_file() {
                return Some(candidate);
            }
        }
    }
    None
}

fn env_candidate_names(raw: &str) -> Vec<String> {
    let mut names = vec![raw.to_string()];
    if cfg!(windows) && !raw.contains('.') {
        for ext in ["exe", "cmd", "bat"] {
            names.push(format!("{raw}.{ext}"));
        }
    }
    names
}

/// Pure program resolver: env override wins, then PATH scan, then the npm
/// global prefix directory, then the bare fallback name.
pub fn resolve_program_with(
    env_raw: Option<&str>,
    path_dirs: &[PathBuf],
    npm_prefix_dir: Option<&Path>,
    names: &[&str],
    fallback: &str,
) -> ProgramResolution {
    if let Some(raw) = env_raw.map(str::trim).filter(|value| !value.is_empty()) {
        if raw.contains('/') || raw.contains('\\') {
            let path = PathBuf::from(raw);
            let found = path.is_file();
            return ProgramResolution {
                program: path,
                found,
            };
        }
        let candidate_names = env_candidate_names(raw);
        let candidate_refs: Vec<&str> = candidate_names.iter().map(String::as_str).collect();
        if let Some(found) = find_program_in_dirs(path_dirs, &candidate_refs) {
            return ProgramResolution {
                program: found,
                found: true,
            };
        }
        if let Some(dir) = npm_prefix_dir {
            if let Some(found) = find_program_in_dirs(&[dir.to_path_buf()], &candidate_refs) {
                return ProgramResolution {
                    program: found,
                    found: true,
                };
            }
        }
        return ProgramResolution {
            program: PathBuf::from(raw),
            found: false,
        };
    }
    if let Some(found) = find_program_in_dirs(path_dirs, names) {
        return ProgramResolution {
            program: found,
            found: true,
        };
    }
    if let Some(dir) = npm_prefix_dir {
        if let Some(found) = find_program_in_dirs(&[dir.to_path_buf()], names) {
            return ProgramResolution {
                program: found,
                found: true,
            };
        }
    }
    ProgramResolution {
        program: PathBuf::from(fallback),
        found: false,
    }
}

fn path_dirs() -> Vec<PathBuf> {
    std::env::var_os("PATH")
        .map(|value| std::env::split_paths(&value).collect())
        .unwrap_or_default()
}

fn resolve_program_live(
    env_keys: &[&str],
    names: &[&str],
    fallback: &str,
    include_npm_prefix: bool,
) -> ProgramResolution {
    let env_raw = env_override_value(env_keys);
    let dirs = path_dirs();
    if let Some(raw) = env_raw.as_deref() {
        // Avoid spawning `npm prefix -g` unless the env override is a bare
        // command name that was not found on PATH.
        let quick = resolve_program_with(Some(raw), &dirs, None, names, fallback);
        if quick.found || raw.contains('/') || raw.contains('\\') {
            return quick;
        }
        let npm_dir = if include_npm_prefix {
            npm_global_prefix_dir()
        } else {
            None
        };
        return resolve_program_with(Some(raw), &dirs, npm_dir.as_deref(), names, fallback);
    }
    if let Some(found) = find_program_in_dirs(&dirs, names) {
        return ProgramResolution {
            program: found,
            found: true,
        };
    }
    if include_npm_prefix {
        if let Some(npm_dir) = npm_global_prefix_dir() {
            if let Some(found) = find_program_in_dirs(&[npm_dir], names) {
                return ProgramResolution {
                    program: found,
                    found: true,
                };
            }
        }
    }
    ProgramResolution {
        program: PathBuf::from(fallback),
        found: false,
    }
}

pub fn npm_program_names() -> &'static [&'static str] {
    if cfg!(windows) {
        NPM_PROGRAM_NAMES_WINDOWS
    } else {
        NPM_PROGRAM_NAMES_UNIX
    }
}

pub fn npm_fallback_name() -> &'static str {
    if cfg!(windows) {
        "npm.cmd"
    } else {
        "npm"
    }
}

pub fn resolve_npm_program_detailed() -> ProgramResolution {
    resolve_program_live(
        &["MDA_NPM_BIN"],
        npm_program_names(),
        npm_fallback_name(),
        false,
    )
}

/// Resolve the npm executable (env `MDA_NPM_BIN`, PATH scan preferring
/// `npm.cmd` on Windows, else bare fallback).
pub fn resolve_npm_program() -> PathBuf {
    resolve_npm_program_detailed().program
}

fn home_dir() -> Option<PathBuf> {
    #[cfg(windows)]
    let keys = ["USERPROFILE", "HOME"];
    #[cfg(not(windows))]
    let keys = ["HOME", "USERPROFILE"];
    keys.iter().find_map(|key| {
        std::env::var_os(key)
            .map(PathBuf::from)
            .filter(|path| !path.as_os_str().is_empty())
    })
}

fn parse_leading_u64(raw: &str) -> Option<u64> {
    let digits: String = raw.chars().take_while(char::is_ascii_digit).collect();
    if digits.is_empty() {
        return None;
    }
    digits.parse().ok()
}

/// Parse a leading `major.minor.patch` version from a directory name such as
/// `2.5.1-x64`. Returns `None` when no numeric triplet leads the name.
fn parse_semver_prefix(name: &str) -> Option<(u64, u64, u64)> {
    let mut parts = name.split('.');
    let major = parse_leading_u64(parts.next()?)?;
    let minor = parse_leading_u64(parts.next()?)?;
    let patch = parse_leading_u64(parts.next()?)?;
    Some((major, minor, patch))
}

/// Pick the bundled OpenCode Desktop CLI from a version-directory root
/// (e.g. `%APPDATA%\ai.opencode.desktop\cli`). Chooses the highest semver
/// directory containing `opencode-cli.exe`/`opencode-cli`; ties are broken
/// deterministically by directory name so the result does not depend on
/// directory iteration order.
pub fn select_desktop_cli(cli_root: &Path) -> Option<PathBuf> {
    let entries = std::fs::read_dir(cli_root).ok()?;
    let mut best: Option<((u64, u64, u64), String, PathBuf)> = None;
    for entry in entries.flatten() {
        let dir = entry.path();
        if !dir.is_dir() {
            continue;
        }
        let Some(name) = dir.file_name().and_then(|name| name.to_str()) else {
            continue;
        };
        let Some(cli) =
            find_program_in_dirs(std::slice::from_ref(&dir), OPENCODE_DESKTOP_CLI_NAMES)
        else {
            continue;
        };
        let version = parse_semver_prefix(name).unwrap_or((0, 0, 0));
        let better = best.as_ref().is_none_or(|(best_version, best_name, _)| {
            (version, name) > (*best_version, best_name.as_str())
        });
        if better {
            best = Some((version, name.to_string(), cli));
        }
    }
    best.map(|(_, _, cli)| cli)
}

fn opencode_desktop_cli_dirs() -> Vec<PathBuf> {
    let mut dirs = Vec::new();
    if let Some(raw) = env_override_value(&["MDA_OPENCODE_DESKTOP_CLI_DIR"]) {
        dirs.push(PathBuf::from(raw));
    }
    #[cfg(windows)]
    {
        for key in ["APPDATA", "LOCALAPPDATA"] {
            if let Some(base) = std::env::var_os(key) {
                dirs.push(PathBuf::from(base).join("ai.opencode.desktop").join("cli"));
            }
        }
    }
    if let Some(xdg) = std::env::var_os("XDG_CONFIG_HOME") {
        dirs.push(PathBuf::from(xdg).join("ai.opencode.desktop").join("cli"));
    }
    if let Some(home) = home_dir() {
        dirs.push(home.join(".config").join("ai.opencode.desktop").join("cli"));
    }
    dirs
}

fn opencode_known_dirs() -> Vec<PathBuf> {
    let mut dirs = Vec::new();
    if let Some(home) = home_dir() {
        dirs.push(home.join(".opencode").join("bin"));
        dirs.push(home.join(".local").join("bin"));
        dirs.push(home.join("scoop").join("shims"));
    }
    #[cfg(windows)]
    if let Some(local) = std::env::var_os("LOCALAPPDATA") {
        let local = PathBuf::from(local);
        dirs.push(local.join("Microsoft").join("WinGet").join("Links"));
        dirs.push(
            local
                .join("Programs")
                .join("@opencode-aidesktop")
                .join("resources"),
        );
    }
    dirs
}

/// Pure OpenCode resolver with injectable search locations.
///
/// Order: non-empty env override (authoritative), then PATH, npm global
/// prefix, OpenCode Desktop version directories (highest semver bundled CLI)
/// and finally known install directories; falls back to the bare name.
pub fn resolve_opencode_with(
    env_raw: Option<&str>,
    path_dirs: &[PathBuf],
    npm_prefix_dir: Option<&Path>,
    desktop_cli_dirs: &[PathBuf],
    known_dirs: &[PathBuf],
    fallback: &str,
) -> ProgramResolution {
    if env_raw
        .map(str::trim)
        .is_some_and(|value| !value.is_empty())
    {
        return resolve_program_with(
            env_raw,
            path_dirs,
            npm_prefix_dir,
            OPENCODE_PROGRAM_NAMES,
            fallback,
        );
    }
    let base = resolve_program_with(
        None,
        path_dirs,
        npm_prefix_dir,
        OPENCODE_PROGRAM_NAMES,
        fallback,
    );
    if base.found {
        return base;
    }
    for root in desktop_cli_dirs {
        if root.as_os_str().is_empty() {
            continue;
        }
        if let Some(cli) = select_desktop_cli(root) {
            return ProgramResolution {
                program: cli,
                found: true,
            };
        }
    }
    if let Some(found) = find_program_in_dirs(known_dirs, OPENCODE_PROGRAM_NAMES) {
        return ProgramResolution {
            program: found,
            found: true,
        };
    }
    ProgramResolution {
        program: PathBuf::from(fallback),
        found: false,
    }
}

pub fn resolve_opencode_program_detailed() -> ProgramResolution {
    let env_raw = env_override_value(&["MDA_OPENCODE_BIN"]);
    let dirs = path_dirs();
    if let Some(raw) = env_raw.as_deref() {
        let quick =
            resolve_program_with(Some(raw), &dirs, None, OPENCODE_PROGRAM_NAMES, "opencode");
        if quick.found || raw.contains('/') || raw.contains('\\') {
            return quick;
        }
    }
    let npm_dir = npm_global_prefix_dir();
    let desktop_dirs = opencode_desktop_cli_dirs();
    let known_dirs = opencode_known_dirs();
    resolve_opencode_with(
        env_raw.as_deref(),
        &dirs,
        npm_dir.as_deref(),
        &desktop_dirs,
        &known_dirs,
        "opencode",
    )
}

/// Resolve the OpenCode CLI program (env `MDA_OPENCODE_BIN`, PATH scan, npm
/// global prefix scan, bundled OpenCode Desktop CLI, known install dirs, else
/// fallback `opencode`).
pub fn resolve_opencode_program() -> PathBuf {
    resolve_opencode_program_detailed().program
}

fn read_text_prefix_bounded(path: &Path, max_bytes: u64) -> Option<String> {
    let file = std::fs::File::open(path).ok()?;
    let mut buffer = Vec::new();
    file.take(max_bytes).read_to_end(&mut buffer).ok()?;
    Some(String::from_utf8_lossy(&buffer).into_owned())
}

/// Detect an OCM install provided as OpenCode plugin/config across candidate
/// OpenCode config directories (first match wins). Reads only bounded prefixes
/// of small files and never executes anything.
pub fn detect_ocm_plugin_in(config_dirs: &[PathBuf]) -> Option<String> {
    for dir in config_dirs {
        if dir.as_os_str().is_empty() || !dir.is_dir() {
            continue;
        }
        let manifest = dir.join(OCM_MANIFEST_FILE);
        if manifest.is_file() {
            if let Some(text) = read_text_prefix_bounded(&manifest, OCM_MANIFEST_MAX_BYTES) {
                if text.contains(OCM_PLUGIN_MARKER) {
                    return Some(format!(
                        "plugin opencode-master (manifesto) em {}",
                        dir.display()
                    ));
                }
            }
        }
        let plugins_dir = dir.join("plugins");
        if plugins_dir.join("ocm").is_dir() {
            return Some(format!(
                "plugin OCM em {}",
                plugins_dir.join("ocm").display()
            ));
        }
        if let Ok(entries) = std::fs::read_dir(&plugins_dir) {
            let mut names: Vec<String> = entries
                .flatten()
                .filter_map(|entry| entry.file_name().into_string().ok())
                .collect();
            names.sort();
            if let Some(name) = names
                .iter()
                .find(|name| name.starts_with("ocm-") && plugins_dir.join(name).is_dir())
            {
                return Some(format!(
                    "plugin OCM em {}",
                    plugins_dir.join(name).display()
                ));
            }
        }
        let node_module = dir.join("node_modules").join(OCM_PLUGIN_MARKER);
        if node_module.is_dir() {
            return Some(format!(
                "módulo opencode-master em {}",
                node_module.display()
            ));
        }
        for config_name in ["opencode.json", "opencode.jsonc"] {
            let config_path = dir.join(config_name);
            let Ok(metadata) = std::fs::metadata(&config_path) else {
                continue;
            };
            if !metadata.is_file() || metadata.len() > OCM_CONFIG_MAX_BYTES {
                continue;
            }
            if let Some(text) = read_text_prefix_bounded(&config_path, OCM_CONFIG_MAX_BYTES) {
                if text.contains(OCM_PLUGIN_MARKER) {
                    return Some(format!(
                        "config {config_name} referencia opencode-master em {}",
                        dir.display()
                    ));
                }
            }
        }
    }
    None
}

/// Candidate OpenCode config directories for the current user.
pub fn opencode_config_dirs() -> Vec<PathBuf> {
    let mut dirs: Vec<PathBuf> = Vec::new();
    let mut push_unique = |dir: PathBuf| {
        if !dir.as_os_str().is_empty() && !dirs.contains(&dir) {
            dirs.push(dir);
        }
    };
    if let Some(xdg) = std::env::var_os("XDG_CONFIG_HOME") {
        push_unique(PathBuf::from(xdg).join("opencode"));
    }
    if let Some(home) = home_dir() {
        push_unique(home.join(".config").join("opencode"));
        push_unique(home.join(".opencode"));
    }
    #[cfg(windows)]
    if let Some(appdata) = std::env::var_os("APPDATA") {
        push_unique(PathBuf::from(appdata).join("opencode"));
    }
    dirs
}

/// Detect OCM installed as an OpenCode plugin in the current user's OpenCode
/// config directories. Returns a short description (config dir + evidence) or
/// `None` when no OCM plugin layout is found.
pub fn detect_ocm_plugin() -> Option<String> {
    detect_ocm_plugin_in(&opencode_config_dirs())
}

pub fn resolve_ocm_program_detailed() -> ProgramResolution {
    resolve_program_live(&["MDA_OCM_BIN", "OCM_BIN"], OCM_PROGRAM_NAMES, "ocm", true)
}

/// Resolve the OCM CLI program (env `MDA_OCM_BIN`/`OCM_BIN`, PATH scan, npm
/// global prefix scan, else fallback `ocm`).
pub fn resolve_ocm_program() -> PathBuf {
    resolve_ocm_program_detailed().program
}

fn parse_npm_prefix_output(output: &str) -> Option<PathBuf> {
    let line = output
        .lines()
        .map(str::trim)
        .find(|line| !line.is_empty())?;
    if line.chars().count() > MAX_PREFIX_CHARS || line.chars().any(char::is_control) {
        return None;
    }
    Some(PathBuf::from(line))
}

fn discover_npm_prefix_from(
    appdata: Option<&Path>,
    npm_prefix_runner: impl FnOnce() -> Option<String>,
) -> Option<PathBuf> {
    if let Some(appdata) = appdata {
        let dir = appdata.join("npm");
        if dir.is_dir() {
            return Some(dir);
        }
    }
    let output = npm_prefix_runner()?;
    parse_npm_prefix_output(&output)
}

fn run_command_stdout_with_timeout(
    program: &Path,
    args: &[&str],
    timeout: Duration,
) -> Option<(Option<i32>, String)> {
    use std::io::Read;
    use std::process::Stdio;
    let mut child = Command::new(program)
        .args(args)
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::null())
        .spawn()
        .ok()?;
    let mut stdout = child.stdout.take()?;
    let reader = std::thread::spawn(move || {
        let mut buffer = Vec::new();
        let mut chunk = [0u8; 4096];
        loop {
            match stdout.read(&mut chunk) {
                Ok(0) => break,
                Ok(read) => {
                    let remaining = NPM_PREFIX_MAX_OUTPUT_BYTES.saturating_sub(buffer.len());
                    if remaining > 0 {
                        buffer.extend_from_slice(&chunk[..read.min(remaining)]);
                    }
                }
                Err(err) if err.kind() == std::io::ErrorKind::Interrupted => continue,
                Err(_) => break,
            }
        }
        buffer
    });
    let started = Instant::now();
    let exit = loop {
        match child.try_wait() {
            Ok(Some(status)) => break Some(status.code()),
            Ok(None) => {
                if started.elapsed() >= timeout {
                    let _ = child.kill();
                    let _ = child.wait();
                    break None;
                }
                std::thread::sleep(Duration::from_millis(25));
            }
            Err(_) => {
                let _ = child.kill();
                let _ = child.wait();
                break None;
            }
        }
    };
    let exit = exit?;
    let bytes = reader.join().unwrap_or_default();
    Some((exit, String::from_utf8_lossy(&bytes).into_owned()))
}

fn discover_npm_global_prefix() -> Option<PathBuf> {
    let appdata = {
        #[cfg(windows)]
        {
            std::env::var_os("APPDATA").map(PathBuf::from)
        }
        #[cfg(not(windows))]
        {
            None
        }
    };
    discover_npm_prefix_from(appdata.as_deref(), || {
        let npm = resolve_npm_program();
        let (code, stdout) = run_command_stdout_with_timeout(
            &npm,
            &["prefix", "-g"],
            Duration::from_millis(NPM_PREFIX_TIMEOUT_MS),
        )?;
        (code == Some(0)).then_some(stdout)
    })
}

static NPM_PREFIX_CACHE: Mutex<Option<Option<PathBuf>>> = Mutex::new(None);

/// Locate the npm global prefix directory used to find globally-installed
/// CLIs (`opencode`, `ocm`). Checked order: `MDA_NPM_PREFIX`, `%APPDATA%\npm`
/// on Windows when it exists, then `npm prefix -g` (bounded to ~5 s). The
/// discovered value is cached; call [`invalidate_npm_prefix_cache`] after an
/// install changes the layout.
pub fn npm_global_prefix_dir() -> Option<PathBuf> {
    if let Some(raw) = env_override_value(&["MDA_NPM_PREFIX"]) {
        return Some(PathBuf::from(raw));
    }
    if let Ok(cache) = NPM_PREFIX_CACHE.lock() {
        if let Some(cached) = cache.as_ref() {
            return cached.clone();
        }
    }
    let discovered = discover_npm_global_prefix();
    let mut guard = NPM_PREFIX_CACHE
        .lock()
        .unwrap_or_else(|poisoned| poisoned.into_inner());
    guard.get_or_insert(discovered).clone()
}

/// Drop the cached npm global prefix so the next resolution re-probes.
pub fn invalidate_npm_prefix_cache() {
    if let Ok(mut cache) = NPM_PREFIX_CACHE.lock() {
        *cache = None;
    }
}

/// Direct (shell-free) runner for allow-listed OCM commands.
#[derive(Debug, Clone)]
pub struct OcmBridge {
    program: PathBuf,
}

impl Default for OcmBridge {
    fn default() -> Self {
        Self::from_env()
    }
}

impl OcmBridge {
    pub fn new(program: impl Into<PathBuf>) -> Self {
        Self {
            program: program.into(),
        }
    }

    pub fn with_program(program: impl Into<PathBuf>) -> Self {
        Self::new(program)
    }

    /// Resolve the `ocm` CLI fresh from env/PATH/npm global prefix so a global
    /// npm install is picked up without restarting the app.
    pub fn from_env() -> Self {
        Self {
            program: resolve_ocm_program(),
        }
    }

    pub fn program(&self) -> &Path {
        &self.program
    }

    /// Build a command only if the policy permits it without approval.
    pub fn build_command(&self, args: &[String]) -> Result<Command, OcmError> {
        self.build_command_with_approval(args, false)
    }

    /// Build a command; mutating commands are only permitted when the caller
    /// has already obtained explicit user approval for these exact args.
    pub fn build_command_with_approval(
        &self,
        args: &[String],
        approved: bool,
    ) -> Result<Command, OcmError> {
        match classify_args(args) {
            OcmAccess::Allow => {}
            OcmAccess::RequiresApproval if approved => {}
            OcmAccess::RequiresApproval => {
                return Err(OcmError::ApprovalRequired(args.join(" ")));
            }
            OcmAccess::Denied(reason) => return Err(OcmError::Denied(reason)),
        }
        let mut command = Command::new(&self.program);
        command.args(args);
        Ok(command)
    }

    /// Run an allow-listed command and return redacted output.
    pub fn run(&self, args: &[String]) -> Result<OcmOutput, OcmError> {
        self.run_with_approval(args, false)
    }

    /// Run an allow-listed command with optional explicit approval for a
    /// mutating command. Denied commands stay denied even when `approved`.
    pub fn run_with_approval(
        &self,
        args: &[String],
        approved: bool,
    ) -> Result<OcmOutput, OcmError> {
        let access = classify_args(args);
        let mut command = self.build_command_with_approval(args, approved)?;
        let output = command
            .output()
            .map_err(|err| OcmError::Spawn(err.to_string()))?;
        Ok(OcmOutput {
            access,
            success: output.status.success(),
            exit_code: output.status.code(),
            stdout: redact_sensitive(&String::from_utf8_lossy(&output.stdout)),
            stderr: redact_sensitive(&String::from_utf8_lossy(&output.stderr)),
        })
    }
}

/// Supported OpenCode/OCM automation profiles exposed by the app.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum OcmAutomationProfile {
    Orchestrate,
    Plan,
}

impl OcmAutomationProfile {
    /// Parse a profile name, trimming and ASCII-lowercasing the input.
    ///
    /// Unknown profiles fail closed with a message listing the allowed values.
    pub fn parse(raw: &str) -> Result<Self, String> {
        match raw.trim().to_ascii_lowercase().as_str() {
            "orchestrate" => Ok(Self::Orchestrate),
            "plan" => Ok(Self::Plan),
            other => {
                let preview: String = other.chars().take(40).collect();
                Err(format!(
                    "unsupported OCM automation profile `{preview}`; allowed profiles: orchestrate, plan"
                ))
            }
        }
    }

    pub fn as_str(self) -> &'static str {
        match self {
            Self::Orchestrate => "orchestrate",
            Self::Plan => "plan",
        }
    }

    pub fn slash_command(self) -> &'static str {
        match self {
            Self::Orchestrate => "/orchestrate",
            Self::Plan => "/plan",
        }
    }
}

/// Maximum accepted length (Unicode scalar values) of an automation task.
pub const MAX_OCM_AUTOMATION_TASK_CHARS: usize = 1000;

/// Characters that are unsafe to type into a terminal even though they are
/// not C0/C1 controls: Unicode line/paragraph separators, invisible format
/// characters (`Cf` category) and bidi overrides that could spoof or split
/// the rendered task text.
fn is_unsafe_task_char(c: char) -> bool {
    c.is_control()
        || matches!(
            c,
            // Line and paragraph separators.
            '\u{2028}' | '\u{2029}'
                // Unicode `Cf` (format) characters, explicit ranges.
                | '\u{00AD}'
                | '\u{0600}'..='\u{0605}'
                | '\u{061C}'
                | '\u{06DD}'
                | '\u{070F}'
                | '\u{0890}'..='\u{0891}'
                | '\u{08E2}'
                | '\u{180E}'
                | '\u{200B}'..='\u{200F}'
                | '\u{202A}'..='\u{202E}'
                | '\u{2060}'..='\u{2064}'
                | '\u{2066}'..='\u{206F}'
                | '\u{FEFF}'
                | '\u{FFF9}'..='\u{FFFB}'
                | '\u{110BD}'
                | '\u{110CD}'
                | '\u{13430}'..='\u{1343F}'
                | '\u{13440}'..='\u{13455}'
                | '\u{1BCA0}'..='\u{1BCA3}'
                | '\u{1D173}'..='\u{1D17A}'
                | '\u{E0001}'
                | '\u{E0020}'..='\u{E007F}'
        )
}

/// Build the text to type/submit in a terminal for an OCM automation profile.
///
/// This is plain text only: no shell quoting or concatenation is performed.
/// Control characters in the raw task (including `\r`, `\n`, `\t`, NUL) are
/// rejected because a newline would submit the slash command early. Invisible
/// format/bidi characters are rejected as well to prevent terminal text spoofing.
pub fn build_ocm_slash_command(profile: &str, task: Option<&str>) -> Result<String, String> {
    let profile = OcmAutomationProfile::parse(profile)?;
    let slash = profile.slash_command();
    let Some(task) = task else {
        return Ok(slash.to_string());
    };
    if task.chars().any(is_unsafe_task_char) {
        return Err(
            "task must not contain control characters or invisible format/bidi characters"
                .to_string(),
        );
    }
    let trimmed = task.trim();
    if trimmed.is_empty() {
        return Ok(slash.to_string());
    }
    let len = trimmed.chars().count();
    if len > MAX_OCM_AUTOMATION_TASK_CHARS {
        return Err(format!(
            "task is too long ({len} chars, max {MAX_OCM_AUTOMATION_TASK_CHARS})"
        ));
    }
    Ok(format!("{slash} {trimmed}"))
}

/// Maximum accepted length (Unicode scalar values) of a project directory path.
pub const MAX_PROJECT_DIR_CHARS: usize = 1024;

/// Validate a raw project directory path without touching the filesystem.
///
/// Trims surrounding whitespace, rejects empty input, control characters,
/// overlong input and relative paths. Returns the trimmed path string.
pub fn validate_project_dir_raw(raw: &str) -> Result<String, String> {
    if raw.chars().any(char::is_control) {
        return Err("project directory must not contain control characters".to_string());
    }
    let trimmed = raw.trim();
    if trimmed.is_empty() {
        return Err("project directory must not be empty".to_string());
    }
    let len = trimmed.chars().count();
    if len > MAX_PROJECT_DIR_CHARS {
        return Err(format!(
            "project directory is too long ({len} chars, max {MAX_PROJECT_DIR_CHARS})"
        ));
    }
    if trimmed.starts_with("\\\\") || trimmed.starts_with("//") {
        return Err(
            "Use um caminho local absoluto de unidade, ex.: C:\\projetos\\app.".to_string(),
        );
    }
    if !Path::new(trimmed).is_absolute() {
        return Err("project directory must be an absolute path".to_string());
    }
    Ok(trimmed.to_string())
}

const INVALID_LOCAL_PROJECT_DIR: &str =
    "Use um caminho local absoluto de unidade, ex.: C:\\projetos\\app.";

/// Strip the Windows verbatim prefix (`\\?\`) from canonical drive-letter paths.
///
/// `\\?\C:\Users\app` (and forward-slash variants) becomes `C:\Users\app`.
/// UNC (`\\?\UNC\server\share`) and other device forms such as
/// `\\?\Volume{guid}\...` are rejected; non-verbatim paths pass through.
fn strip_verbatim_prefix(path: &Path) -> Result<PathBuf, String> {
    let Some(text) = path.to_str() else {
        return Err(INVALID_LOCAL_PROJECT_DIR.to_string());
    };
    let Some(rest) = text.strip_prefix(r"\\?\") else {
        return Ok(path.to_path_buf());
    };
    let bytes = rest.as_bytes();
    if bytes.len() >= 3
        && bytes[0].is_ascii_alphabetic()
        && bytes[1] == b':'
        && matches!(bytes[2], b'\\' | b'/')
    {
        return Ok(PathBuf::from(rest.replace('/', "\\")));
    }
    Err(INVALID_LOCAL_PROJECT_DIR.to_string())
}

fn validate_resolved_project_path(path: &Path) -> Result<(), String> {
    let Some(text) = path.to_str() else {
        return Err(INVALID_LOCAL_PROJECT_DIR.to_string());
    };
    if text.chars().any(char::is_control)
        || text.starts_with("\\\\")
        || text.starts_with("//")
        || !path.is_absolute()
    {
        return Err(INVALID_LOCAL_PROJECT_DIR.to_string());
    }
    #[cfg(windows)]
    {
        let bytes = text.as_bytes();
        if bytes.len() < 3
            || !bytes[0].is_ascii_alphabetic()
            || bytes[1] != b':'
            || !matches!(bytes[2], b'\\' | b'/')
        {
            return Err(INVALID_LOCAL_PROJECT_DIR.to_string());
        }
    }
    Ok(())
}

/// Validate and resolve an existing project directory to a canonical path.
///
/// The directory does not need to be a git repository. Windows verbatim
/// prefixes are stripped so the returned path works with `cmd.exe` and other
/// child tooling.
pub fn resolve_project_dir(raw: &str) -> Result<PathBuf, String> {
    let trimmed = validate_project_dir_raw(raw)?;
    let path = Path::new(&trimmed);
    if !path.is_dir() {
        return Err("project directory does not exist or is not a directory".to_string());
    }
    let canonical = std::fs::canonicalize(path)
        .map_err(|err| format!("failed to resolve project directory: {err}"))?;
    let normalized = strip_verbatim_prefix(&canonical)?;
    validate_resolved_project_path(&normalized)?;
    Ok(normalized)
}

/// Server name used for the MultiDive MCP entry in OpenCode/OCM config.
pub const OCM_MCP_SERVER_NAME: &str = "multidive";

const OCM_MCP_REDACTED_AUTHORIZATION: &str = "Bearer ***";
const MIN_OCM_MCP_TOKEN_CHARS: usize = 16;
const MAX_OCM_MCP_TOKEN_CHARS: usize = 512;

/// Generated OpenCode/OCM MCP preset for the MultiDive server.
#[derive(Clone, PartialEq, Eq)]
pub struct OcmMcpPreset {
    pub server_name: &'static str,
    pub url: String,
    /// Pretty-printed JSON containing the real bearer token (copy to clipboard only).
    pub config_json: String,
    /// Same JSON with the Authorization header replaced by `Bearer ***`.
    pub redacted_config_json: String,
}

impl std::fmt::Debug for OcmMcpPreset {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("OcmMcpPreset")
            .field("server_name", &self.server_name)
            .field("url", &self.url)
            .field("config_json", &"<redacted>")
            .field("redacted_config_json", &self.redacted_config_json)
            .finish()
    }
}

/// Validate a loopback MCP endpoint URL.
///
/// Accepts only `http://127.0.0.1:<port>/mcp`, `http://localhost:<port>/mcp`
/// or `http://[::1]:<port>/mcp` with a lowercase scheme/host and a port in
/// `1..=65535`. Returns the trimmed canonical URL. Error messages never echo
/// the rejected input.
pub fn validate_mcp_loopback_url(raw: &str) -> Result<String, String> {
    if raw.chars().any(char::is_control) {
        return Err("MCP URL must not contain control characters".to_string());
    }
    let trimmed = raw.trim();
    if trimmed.chars().any(char::is_whitespace) {
        return Err("MCP URL must not contain whitespace".to_string());
    }
    let Some(rest) = trimmed.strip_prefix("http://") else {
        return Err(
            "MCP URL must use http:// on a loopback host (127.0.0.1, localhost or [::1])"
                .to_string(),
        );
    };
    let Some((authority, path)) = rest.split_once('/') else {
        return Err("MCP URL must end with the path /mcp".to_string());
    };
    if path != "mcp" {
        return Err("MCP URL must use exactly the path /mcp".to_string());
    }
    if authority.contains('@') {
        return Err("MCP URL must not contain userinfo".to_string());
    }
    if authority.contains('?') || authority.contains('#') || path.contains(['?', '#']) {
        return Err("MCP URL must not contain a query or fragment".to_string());
    }

    let (host, port_raw) = if let Some(ipv6_rest) = authority.strip_prefix("[::1]") {
        let Some(port_raw) = ipv6_rest.strip_prefix(':') else {
            return Err("MCP URL must include a loopback port".to_string());
        };
        ("[::1]", port_raw)
    } else if let Some((host, port_raw)) = authority.rsplit_once(':') {
        if host != "localhost" && host != "127.0.0.1" {
            return Err(
                "MCP URL host must be loopback (127.0.0.1, localhost or [::1])".to_string(),
            );
        }
        (host, port_raw)
    } else {
        return Err("MCP URL must include a loopback port".to_string());
    };

    if port_raw.is_empty() || !port_raw.bytes().all(|b| b.is_ascii_digit()) {
        return Err("MCP URL port must be a number in 1..=65535".to_string());
    }
    let port: u16 = port_raw
        .parse()
        .map_err(|_| "MCP URL port must be a number in 1..=65535".to_string())?;
    if port == 0 {
        return Err("MCP URL port must be a number in 1..=65535".to_string());
    }

    Ok(format!("http://{host}:{port}/mcp"))
}

fn is_mcp_token_char(byte: u8) -> bool {
    byte.is_ascii_alphanumeric() || matches!(byte, b'.' | b'_' | b'~' | b'+' | b'/' | b'-' | b'=')
}

/// Validate a bearer token intended for the MCP `Authorization` header.
///
/// Length must be 16..=512 ASCII bytes from the header-safe set
/// `[A-Za-z0-9._~+/=-]`. Leading/trailing whitespace is rejected rather than
/// trimmed. Error messages never echo the token.
pub fn validate_mcp_token(raw: &str) -> Result<String, String> {
    let len = raw.len();
    if !(MIN_OCM_MCP_TOKEN_CHARS..=MAX_OCM_MCP_TOKEN_CHARS).contains(&len) {
        return Err(format!(
            "MCP token length must be between {MIN_OCM_MCP_TOKEN_CHARS} and {MAX_OCM_MCP_TOKEN_CHARS} bytes"
        ));
    }
    if raw.chars().any(|c| c.is_whitespace() || c.is_control()) {
        return Err("MCP token must not contain whitespace or control characters".to_string());
    }
    if !raw.bytes().all(is_mcp_token_char) {
        return Err(
            "MCP token may only contain ASCII letters, digits and . _ ~ + / - =".to_string(),
        );
    }
    Ok(raw.to_string())
}

fn build_mcp_config_json(url: &str, authorization: &str) -> Result<String, String> {
    let mut headers = serde_json::Map::new();
    headers.insert(
        "Authorization".to_string(),
        serde_json::Value::String(authorization.to_string()),
    );
    let mut server = serde_json::Map::new();
    server.insert(
        "type".to_string(),
        serde_json::Value::String("remote".to_string()),
    );
    server.insert(
        "url".to_string(),
        serde_json::Value::String(url.to_string()),
    );
    server.insert("headers".to_string(), serde_json::Value::Object(headers));
    server.insert("enabled".to_string(), serde_json::Value::Bool(true));
    let mut mcp = serde_json::Map::new();
    mcp.insert(
        OCM_MCP_SERVER_NAME.to_string(),
        serde_json::Value::Object(server),
    );
    let mut root = serde_json::Map::new();
    root.insert("mcp".to_string(), serde_json::Value::Object(mcp));
    serde_json::to_string_pretty(&serde_json::Value::Object(root))
        .map_err(|err| format!("failed to serialize MCP preset JSON: {err}"))
}

/// Build the OpenCode/OCM MCP preset for the MultiDive server.
pub fn build_ocm_mcp_preset(url: &str, token: &str) -> Result<OcmMcpPreset, String> {
    let url = validate_mcp_loopback_url(url)?;
    let token = validate_mcp_token(token)?;
    let config_json = build_mcp_config_json(&url, &format!("Bearer {token}"))?;
    let redacted_config_json = build_mcp_config_json(&url, OCM_MCP_REDACTED_AUTHORIZATION)?;
    Ok(OcmMcpPreset {
        server_name: OCM_MCP_SERVER_NAME,
        url,
        config_json,
        redacted_config_json,
    })
}

/// Redact the MultiDive MCP `Authorization` header inside a preset JSON string.
///
/// Returns an error when the JSON is invalid or does not contain the expected
/// `mcp.multidive.headers.Authorization` string.
pub fn redact_ocm_mcp_config_json(config_json: &str) -> Result<String, String> {
    let mut value: serde_json::Value = serde_json::from_str(config_json)
        .map_err(|err| format!("invalid OCM MCP preset JSON: {err}"))?;
    let root = value
        .as_object_mut()
        .ok_or("OCM MCP preset JSON must be an object")?;
    let mcp = root
        .get_mut("mcp")
        .and_then(serde_json::Value::as_object_mut)
        .ok_or("OCM MCP preset JSON is missing the `mcp` object")?;
    let server = mcp
        .get_mut(OCM_MCP_SERVER_NAME)
        .and_then(serde_json::Value::as_object_mut)
        .ok_or("OCM MCP preset JSON is missing the `mcp.multidive` object")?;
    let headers = server
        .get_mut("headers")
        .and_then(serde_json::Value::as_object_mut)
        .ok_or("OCM MCP preset JSON is missing the `mcp.multidive.headers` object")?;
    let authorization = headers
        .get_mut("Authorization")
        .ok_or("OCM MCP preset JSON is missing `mcp.multidive.headers.Authorization`")?;
    if !authorization.is_string() {
        return Err("OCM MCP preset `Authorization` header must be a string".to_string());
    }
    *authorization = serde_json::Value::String(OCM_MCP_REDACTED_AUTHORIZATION.to_string());
    serde_json::to_string_pretty(&value)
        .map_err(|err| format!("failed to serialize redacted MCP preset JSON: {err}"))
}

#[cfg(test)]
mod tests {
    use super::*;

    fn args(items: &[&str]) -> Vec<String> {
        items.iter().map(|s| s.to_string()).collect()
    }

    #[test]
    fn mixed_commands_fail_closed_for_unknown_subcommands_and_flags() {
        assert_eq!(
            classify_args(&args(&["skills", "list", "--json"])),
            OcmAccess::Allow
        );
        assert_eq!(classify_args(&args(&["rules"])), OcmAccess::Allow);
        for items in [
            vec!["skills", "import", "x"],
            vec!["skills", "list", "import"],
            vec!["skills", "list", "extra-positional"],
            vec!["rules", "list", "--enable"],
            vec!["rules", "add", "x"],
            vec!["mcp", "apply", "preset"],
            vec!["worktree", "switch", "other"],
            vec!["skills", "profile", "full"],
            vec!["rules", "list", "remove"],
        ] {
            assert_eq!(
                classify_args(&args(&items)),
                OcmAccess::RequiresApproval,
                "expected approval for {items:?}"
            );
        }
    }

    #[test]
    fn allows_read_only_commands() {
        for command in ["version", "doctor", "list", "models", "memory", "sessions"] {
            assert_eq!(classify_args(&args(&[command])), OcmAccess::Allow);
        }
        assert_eq!(classify_args(&args(&["list", "--json"])), OcmAccess::Allow);
        assert_eq!(
            classify_args(&args(&["sessions", "--json", "--verbose"])),
            OcmAccess::Allow
        );
        for items in [
            vec!["memory", "foo"],
            vec!["sessions", "list"],
            vec!["list", "extra"],
            vec!["models", "--enable"],
        ] {
            assert_eq!(
                classify_args(&args(&items)),
                OcmAccess::RequiresApproval,
                "expected approval for {items:?}"
            );
        }
        assert_eq!(
            classify_args(&args(&["secrets", "list", "--json"])),
            OcmAccess::Allow
        );
    }

    #[test]
    fn requires_approval_for_mutations_and_secret_exec() {
        assert_eq!(
            classify_args(&args(&["skills", "enable", "tdd-workflow"])),
            OcmAccess::RequiresApproval
        );
        assert_eq!(
            classify_args(&args(&["rules", "add", "common"])),
            OcmAccess::RequiresApproval
        );
        assert_eq!(
            classify_args(&args(&["worktree", "create", "feat-x"])),
            OcmAccess::RequiresApproval
        );
        assert_eq!(
            classify_args(&args(&["secrets", "exec", "deepseek", "--", "tool"])),
            OcmAccess::RequiresApproval
        );
    }

    #[test]
    fn trims_normalizes_and_strictly_filters_secret_flags() {
        assert_eq!(
            classify_args(&args(&[" Secrets ", " LIST ", " --JSON "])),
            OcmAccess::Allow
        );
        assert_eq!(
            classify_args(&args(&["secrets", "show", "--json"])),
            OcmAccess::Allow
        );
        assert_eq!(
            classify_args(&args(&["secrets", "list", "--json"])),
            OcmAccess::Allow
        );
        for items in [
            vec!["secrets", "show", "anything"],
            vec!["secrets", "list", "extra"],
            vec!["secrets", "list", "--unknown"],
        ] {
            assert_eq!(
                classify_args(&args(&items)),
                OcmAccess::RequiresApproval,
                "expected approval for {items:?}"
            );
        }
        for items in [
            vec!["secrets", "list", "--reveal=true"],
            vec!["secrets", "list", "--reveal=0"],
            vec!["secrets", "list", "--reveal=x"],
            vec![" secrets ", " reveal ", "deepseek"],
            vec!["secrets", "add", "--value=abc"],
        ] {
            let access = classify_args(&args(&items));
            assert!(
                matches!(access, OcmAccess::Denied(_)),
                "expected denied for {items:?}, got {access:?}"
            );
        }
    }

    #[test]
    fn denies_reveal_unknown_and_empty_commands() {
        for items in [
            vec!["secrets", "reveal", "deepseek"],
            vec!["secrets", "add", "--value=abc"],
            vec!["rm", "-rf", "/"],
            vec!["something-unknown"],
            vec!["--help"],
            vec![],
        ] {
            let access = classify_args(&args(&items));
            assert!(
                matches!(access, OcmAccess::Denied(_)),
                "expected denied for {items:?}, got {access:?}"
            );
        }
    }

    #[test]
    fn redacts_keys_tokens_and_json_fields() {
        let raw = "DEEPSEEK_API_KEY=sk-abcdef1234567890\nAuthorization: Bearer eyJhbGciOiJIUzI1NiJ9.payload\n{\"api_key\":\"literal-value\",\"name\":\"ok\"}\ngho_abcdefgh12345678";
        let redacted = redact_sensitive(raw);
        assert!(!redacted.contains("sk-abcdef1234567890"));
        assert!(!redacted.contains("eyJhbGciOiJIUzI1NiJ9"));
        assert!(!redacted.contains("literal-value"));
        assert!(!redacted.contains("gho_abcdefgh12345678"));
        assert!(redacted.contains("DEEPSEEK_API_KEY=***"));
        assert!(redacted.contains("\"name\":\"ok\""));
    }

    #[test]
    fn build_command_rejects_approval_and_denied() {
        let bridge = OcmBridge::new("ocm");
        assert!(matches!(
            bridge.build_command(&args(&["rules", "add", "common"])),
            Err(OcmError::ApprovalRequired(_))
        ));
        assert!(matches!(
            bridge.build_command(&args(&["secrets", "reveal", "x"])),
            Err(OcmError::Denied(_))
        ));
        assert!(bridge.build_command(&args(&["version"])).is_ok());
    }

    #[test]
    fn approval_unlocks_mutations_but_never_denied_commands() {
        let bridge = OcmBridge::new("ocm");
        assert!(bridge
            .build_command_with_approval(&args(&["rules", "add", "common"]), true)
            .is_ok());
        assert!(bridge
            .build_command_with_approval(&args(&["secrets", "exec", "id", "--", "tool"]), true)
            .is_ok());
        assert!(matches!(
            bridge.build_command_with_approval(&args(&["secrets", "reveal", "id"]), true),
            Err(OcmError::Denied(_))
        ));
        assert!(matches!(
            bridge.build_command_with_approval(&args(&["secrets", "add", "--value", "x"]), true),
            Err(OcmError::Denied(_))
        ));
        assert!(matches!(
            bridge.build_command_with_approval(&args(&["rules", "add", "common"]), false),
            Err(OcmError::ApprovalRequired(_))
        ));
    }

    #[test]
    fn parses_automation_profiles_and_rejects_unknown() {
        assert_eq!(
            OcmAutomationProfile::parse("orchestrate"),
            Ok(OcmAutomationProfile::Orchestrate)
        );
        assert_eq!(
            OcmAutomationProfile::parse(" Plan "),
            Ok(OcmAutomationProfile::Plan)
        );
        assert_eq!(
            OcmAutomationProfile::parse("ORCHESTRATE"),
            Ok(OcmAutomationProfile::Orchestrate)
        );
        assert_eq!(OcmAutomationProfile::Plan.as_str(), "plan");
        assert_eq!(OcmAutomationProfile::Orchestrate.as_str(), "orchestrate");
        assert_eq!(
            OcmAutomationProfile::Orchestrate.slash_command(),
            "/orchestrate"
        );
        assert_eq!(OcmAutomationProfile::Plan.slash_command(), "/plan");

        for bad in ["", "  ", "tdd", "orchestrate plan", "/plan"] {
            let err = OcmAutomationProfile::parse(bad).expect_err("unknown profile must fail");
            assert!(err.contains("orchestrate") && err.contains("plan"), "{err}");
        }
    }

    #[test]
    fn builds_slash_commands_without_rewriting_task_text() {
        assert_eq!(
            build_ocm_slash_command("orchestrate", Some("  fix the build  ")),
            Ok("/orchestrate fix the build".to_string())
        );
        assert_eq!(
            build_ocm_slash_command("plan", None),
            Ok("/plan".to_string())
        );
        assert_eq!(
            build_ocm_slash_command("plan", Some("   ")),
            Ok("/plan".to_string())
        );
        // User text is preserved as-is (no shell quoting), including internal punctuation.
        assert_eq!(
            build_ocm_slash_command(" PLAN ", Some("add \"quoted\" $(echo x) && y")),
            Ok("/plan add \"quoted\" $(echo x) && y".to_string())
        );
        assert!(build_ocm_slash_command("unknown", Some("task")).is_err());
    }

    #[test]
    fn rejects_control_and_overlong_tasks() {
        for task in [
            "line1\nline2",
            "line1\rline2",
            "line1\tline2",
            "task\u{0}with nul",
            "\nleading newline",
        ] {
            let err = build_ocm_slash_command("plan", Some(task))
                .expect_err("control char task must fail");
            assert!(err.contains("control"), "{err}");
        }
        let max_task = "a".repeat(MAX_OCM_AUTOMATION_TASK_CHARS);
        assert_eq!(
            build_ocm_slash_command("plan", Some(&max_task)),
            Ok(format!("/plan {max_task}"))
        );
        let overlong = "a".repeat(MAX_OCM_AUTOMATION_TASK_CHARS + 1);
        let err =
            build_ocm_slash_command("plan", Some(&overlong)).expect_err("overlong task must fail");
        assert!(err.contains("too long"), "{err}");
    }

    #[test]
    fn rejects_bidi_and_invisible_format_task_characters() {
        for task in [
            "spoof\u{202E}txt.exe",
            "zero\u{200B}width",
            "lrm\u{200E}mark",
            "between\u{2060}joiner",
            "bom\u{FEFF}prefix",
            "soft\u{00AD}hyphen",
            "line\u{2028}separator",
            "paragraph\u{2029}separator",
            "arabic\u{061C}letter mark",
            "mongolian\u{180E}vowel separator",
            "hieroglyph\u{13440}control",
            "hieroglyph\u{13455}control",
            "interlinear\u{FFF9}anchor",
            "shorthand\u{1BCA0}format",
            "musical\u{1D173}symbol",
            "tag\u{E0001}char",
            "tag\u{E0020}space",
            "kaithi\u{110BD}number",
            "kaithi\u{110CD}number",
        ] {
            let err = build_ocm_slash_command("plan", Some(task))
                .expect_err("format/bidi task char must fail");
            assert!(err.contains("control"), "{err}");
        }
        // Normal accented/typographic text stays accepted as-is.
        assert_eq!(
            build_ocm_slash_command("plan", Some("Ação correta — revisar código")),
            Ok("/plan Ação correta — revisar código".to_string())
        );
    }

    #[test]
    fn validates_project_dir_raw() {
        let base = std::env::temp_dir().to_string_lossy().to_string();
        assert!(validate_project_dir_raw(&format!("  {base}  ")).is_ok());
        let trimmed = validate_project_dir_raw(&format!("  {base}  ")).unwrap();
        assert_eq!(trimmed, base);

        for bad in ["", "   ", "relative/dir", "./relative", "dir"] {
            assert!(
                validate_project_dir_raw(bad).is_err(),
                "expected relative/empty path to fail: {bad:?}"
            );
        }

        let sep = std::path::MAIN_SEPARATOR;
        let with_control = format!("{base}{sep}bad\nname");
        assert!(validate_project_dir_raw(&with_control).is_err());
        let overlong = format!("{base}{sep}{}", "a".repeat(MAX_PROJECT_DIR_CHARS));
        assert!(validate_project_dir_raw(&overlong).is_err());

        // UNC and device-style paths are rejected on every OS.
        for unc in [r"\\server\share", r"//server/share", r"\\?\C:\x"] {
            let err = validate_project_dir_raw(unc)
                .expect_err(&format!("expected UNC/device path to fail: {unc}"));
            assert!(err.contains("caminho local"), "{err}");
        }
        #[cfg(windows)]
        assert_eq!(
            validate_project_dir_raw(r"C:\projetos\app"),
            Ok(r"C:\projetos\app".to_string())
        );
    }

    fn unique_temp_dir(label: &str) -> PathBuf {
        let nanos = std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .map(|d| d.as_nanos())
            .unwrap_or(0);
        std::env::temp_dir().join(format!(
            "mda-ocm-test-{label}-{}-{nanos}",
            std::process::id()
        ))
    }

    #[test]
    fn strips_verbatim_prefix_and_rejects_device_paths() {
        assert_eq!(
            strip_verbatim_prefix(Path::new(r"\\?\C:\Users\app")),
            Ok(PathBuf::from(r"C:\Users\app"))
        );
        assert_eq!(
            strip_verbatim_prefix(Path::new(r"\\?\C:/Users/app")),
            Ok(PathBuf::from(r"C:\Users\app"))
        );
        assert_eq!(
            strip_verbatim_prefix(Path::new(r"C:\Users\app")),
            Ok(PathBuf::from(r"C:\Users\app"))
        );
        for bad in [
            r"\\?\UNC\server\share",
            r"\\?\UNC\server\share\dir",
            r"\\?\Volume{01234567-89ab-cdef-0123-456789abcdef}\dir",
            r"\\?\GLOBALROOT\Device\HarddiskVolume1",
        ] {
            let err = strip_verbatim_prefix(Path::new(bad))
                .expect_err(&format!("expected device path to fail: {bad}"));
            assert!(err.contains("caminho local"), "{err}");
        }
    }

    #[cfg(windows)]
    #[test]
    fn resolved_project_dir_has_no_verbatim_prefix() {
        let dir = unique_temp_dir("strip-verbatim");
        std::fs::create_dir_all(&dir).expect("create unique temp dir");
        let resolved = resolve_project_dir(&dir.to_string_lossy()).expect("temp dir resolves");
        let _ = std::fs::remove_dir_all(&dir);
        let text = resolved.to_string_lossy().to_string();
        assert!(!text.starts_with(r"\\?\"), "verbatim prefix leaked: {text}");
        let bytes = text.as_bytes();
        assert!(
            bytes.len() >= 3
                && bytes[0].is_ascii_alphabetic()
                && bytes[1] == b':'
                && matches!(bytes[2], b'\\' | b'/'),
            "expected drive-letter path, got {text}"
        );
    }

    #[test]
    fn resolves_existing_project_dir_and_rejects_missing() {
        let dir = unique_temp_dir("project");
        std::fs::create_dir_all(&dir).expect("create unique temp dir");
        let raw = dir.to_string_lossy().to_string();
        let resolved = resolve_project_dir(&raw);
        let resolved_is_dir = resolved.as_ref().map(|p| p.is_dir()).unwrap_or(false);
        let _ = std::fs::remove_dir_all(&dir);
        resolved.expect("existing directory must resolve");
        assert!(resolved_is_dir);
        assert!(!dir.exists(), "temp dir must be cleaned up");

        let missing = unique_temp_dir("missing");
        assert!(
            resolve_project_dir(&missing.to_string_lossy()).is_err(),
            "missing directory must fail"
        );
        // File instead of directory is also rejected.
        let file_path = unique_temp_dir("file");
        std::fs::write(&file_path, b"x").expect("create temp file");
        let file_result = resolve_project_dir(&file_path.to_string_lossy());
        let _ = std::fs::remove_file(&file_path);
        assert!(
            file_result.is_err(),
            "file path must not resolve as directory"
        );
    }

    #[test]
    fn validates_loopback_mcp_urls() {
        for (input, expected) in [
            ("http://127.0.0.1:8765/mcp", "http://127.0.0.1:8765/mcp"),
            (" http://localhost:8080/mcp ", "http://localhost:8080/mcp"),
            ("http://[::1]:443/mcp", "http://[::1]:443/mcp"),
            ("http://127.0.0.1:080/mcp", "http://127.0.0.1:80/mcp"),
        ] {
            assert_eq!(
                validate_mcp_loopback_url(input),
                Ok(expected.to_string()),
                "input {input:?}"
            );
        }

        for bad in [
            "https://127.0.0.1:8765/mcp",
            "http://example.com:8765/mcp",
            "http://127.0.0.1.evil:8765/mcp",
            "http://localhost.evil:8765/mcp",
            "http://0.0.0.0:8765/mcp",
            "http://127.0.0.1/mcp",
            "http://127.0.0.1:0/mcp",
            "http://127.0.0.1:65536/mcp",
            "http://127.0.0.1:abc/mcp",
            "http://127.0.0.1:+80/mcp",
            "http://LOCALHOST:8765/mcp",
            "http://user:pass@127.0.0.1:8765/mcp",
            "http://127.0.0.1:8765/mcp?token=supersecretvalue",
            "http://127.0.0.1:8765/mcp#frag",
            "http://127.0.0.1:8765/mcp/",
            "http://127.0.0.1:8765/mcp/extra",
            "http://127.0.0.1:8765/../mcp",
            "http://127.0.0.1:8765/other",
            "http://127.0.0.1:8765",
            "http://127.0.0.1:8765/ mcp",
            "http://127.0.0.1 :8765/mcp",
            "http://local host:8765/mcp",
            "http://127.0.0.1:8765/mcp\n",
            "http://127.0.0.1\t:8765/mcp",
            "http://[::2]:8765/mcp",
        ] {
            let err = validate_mcp_loopback_url(bad)
                .expect_err(&format!("expected URL to be rejected: {bad:?}"));
            assert!(
                !err.contains("supersecretvalue"),
                "error must not leak URL content: {err}"
            );
        }
    }

    #[test]
    fn validates_mcp_tokens() {
        let valid = "tok_abcdef1234567890-_.~+/=";
        assert_eq!(validate_mcp_token(valid), Ok(valid.to_string()));
        assert_eq!(validate_mcp_token(&"a".repeat(16)), Ok("a".repeat(16)));
        assert_eq!(validate_mcp_token(&"a".repeat(512)), Ok("a".repeat(512)));

        for bad in [
            "".to_string(),
            "short".to_string(),
            "a".repeat(15),
            "a".repeat(513),
            format!(" {valid}"),
            format!("{valid} "),
            "abcdefghijklmnop qrstuvwxyz".to_string(),
            "abcdefghijklmnop\"qrstuvwx".to_string(),
            "abcdefghijklmnop'qrstuvwx".to_string(),
            "abcdefghijklmnop\nqrstuvwx".to_string(),
            "abcdefghijklmnop\tqrstuvwx".to_string(),
            "abcdefghijklmnop\u{0}qrstuvwx".to_string(),
            "abcdefghijklmnop:qrstuvwx".to_string(),
            "abcdefghijklmnopéqrstuvwx".to_string(),
        ] {
            let err = validate_mcp_token(&bad)
                .expect_err(&format!("expected token to be rejected: {bad:?}"));
            assert!(
                !err.contains("qrstuvwx") && !err.contains("abcdefgh"),
                "error must not echo token: {err}"
            );
        }
    }

    #[test]
    fn builds_and_redacts_mcp_preset_json() {
        let url = "http://127.0.0.1:8765/mcp";
        let token = "tok_abcdef1234567890_XYZ";
        let preset = build_ocm_mcp_preset(&format!(" {url} "), token).expect("valid preset");
        assert_eq!(preset.server_name, OCM_MCP_SERVER_NAME);
        assert_eq!(preset.url, url);

        let parsed: serde_json::Value =
            serde_json::from_str(&preset.config_json).expect("config_json parses");
        let server = &parsed["mcp"][OCM_MCP_SERVER_NAME];
        assert_eq!(server["type"], "remote");
        assert_eq!(server["url"], url);
        assert_eq!(server["enabled"], true);
        assert_eq!(
            server["headers"]["Authorization"],
            format!("Bearer {token}")
        );
        assert!(preset.config_json.contains(&format!("Bearer {token}")));

        let redacted: serde_json::Value =
            serde_json::from_str(&preset.redacted_config_json).expect("redacted JSON parses");
        assert_eq!(redacted["mcp"][OCM_MCP_SERVER_NAME]["type"], "remote");
        assert_eq!(redacted["mcp"][OCM_MCP_SERVER_NAME]["url"], url);
        assert_eq!(redacted["mcp"][OCM_MCP_SERVER_NAME]["enabled"], true);
        assert_eq!(
            redacted["mcp"][OCM_MCP_SERVER_NAME]["headers"]["Authorization"],
            "Bearer ***"
        );
        assert!(!preset.redacted_config_json.contains(token));

        // Structural redaction helper reproduces the redacted preset and is idempotent.
        let helper_redacted =
            redact_ocm_mcp_config_json(&preset.config_json).expect("redacts valid config");
        assert_eq!(helper_redacted, preset.redacted_config_json);
        assert_eq!(
            redact_ocm_mcp_config_json(&helper_redacted).expect("redaction is idempotent"),
            preset.redacted_config_json
        );
        assert!(!helper_redacted.contains(token));
    }

    #[test]
    fn mcp_preset_debug_never_prints_token() {
        let url = "http://127.0.0.1:8765/mcp";
        let token = "tok_abcdef1234567890_XYZ";
        let preset = build_ocm_mcp_preset(url, token).expect("valid preset");

        let debug = format!("{preset:?}");
        assert!(!debug.contains(token), "debug leaked token: {debug}");
        assert!(
            !debug.contains("Bearer tok_"),
            "debug leaked header: {debug}"
        );
        assert!(debug.contains("<redacted>"), "{debug}");
        assert!(debug.contains("OcmMcpPreset"), "{debug}");
        assert!(debug.contains(url), "{debug}");
        assert!(debug.contains("Bearer ***"), "{debug}");
        // Clone/PartialEq still work after replacing the derived Debug.
        assert_eq!(preset.clone(), preset);
    }

    #[test]
    fn mcp_preset_and_redaction_errors() {
        assert!(
            build_ocm_mcp_preset("http://example.com:8765/mcp", "tok_abcdef1234567890").is_err()
        );
        assert!(build_ocm_mcp_preset("http://127.0.0.1:8765/mcp", "short").is_err());

        assert!(redact_ocm_mcp_config_json("not json").is_err());
        assert!(redact_ocm_mcp_config_json("[]").is_err());
        assert!(redact_ocm_mcp_config_json("{}").is_err());
        assert!(redact_ocm_mcp_config_json(r#"{"mcp":{"other":{}}}"#).is_err());
        assert!(redact_ocm_mcp_config_json(r#"{"mcp":{"multidive":{"headers":{}}}}"#).is_err());
        assert!(redact_ocm_mcp_config_json(
            r#"{"mcp":{"multidive":{"headers":{"Authorization":123}}}}"#
        )
        .is_err());
    }

    #[test]
    fn resolves_programs_from_env_path_npm_prefix_and_fallback() {
        let base = unique_temp_dir("resolve");
        let path_dir = base.join("path");
        let npm_dir = base.join("npm");
        std::fs::create_dir_all(&path_dir).unwrap();
        std::fs::create_dir_all(&npm_dir).unwrap();

        // Explicit path override wins and reports found only if the file exists.
        let explicit = path_dir.join("custom-opencode.exe");
        let missing = path_dir.join("missing-opencode.exe");
        let resolution = resolve_program_with(
            Some("  custom  "),
            std::slice::from_ref(&path_dir),
            None,
            OPENCODE_PROGRAM_NAMES,
            "opencode",
        );
        assert!(
            !resolution.found && resolution.program.as_os_str() == "custom",
            "unexpected resolution: {resolution:?}"
        );
        let resolution = resolve_program_with(
            Some(&format!("  {}  ", explicit.display())),
            &[],
            None,
            OPENCODE_PROGRAM_NAMES,
            "opencode",
        );
        // File does not exist yet -> program preserved, found=false.
        assert_eq!(resolution.program, explicit);
        assert!(!resolution.found);
        std::fs::write(&explicit, b"stub").unwrap();
        let resolution = resolve_program_with(
            Some(&format!("  {}  ", explicit.display())),
            &[],
            None,
            OPENCODE_PROGRAM_NAMES,
            "opencode",
        );
        assert_eq!(resolution.program, explicit);
        assert!(resolution.found);
        let resolution = resolve_program_with(
            Some(&missing.to_string_lossy()),
            &[],
            None,
            OPENCODE_PROGRAM_NAMES,
            "opencode",
        );
        assert_eq!(resolution.program, missing);
        assert!(!resolution.found);

        // PATH scan prefers the declared name order (.exe before .cmd).
        std::fs::write(path_dir.join("opencode.cmd"), b"stub").unwrap();
        std::fs::write(path_dir.join("opencode.exe"), b"stub").unwrap();
        let resolution = resolve_program_with(
            None,
            std::slice::from_ref(&path_dir),
            Some(&npm_dir),
            OPENCODE_PROGRAM_NAMES,
            "opencode",
        );
        assert_eq!(resolution.program, path_dir.join("opencode.exe"));
        assert!(resolution.found);

        // Falls back to the npm global prefix when PATH has nothing.
        let other_dir = base.join("empty-path");
        std::fs::create_dir_all(&other_dir).unwrap();
        std::fs::write(npm_dir.join("ocm.cmd"), b"stub").unwrap();
        let resolution = resolve_program_with(
            None,
            std::slice::from_ref(&other_dir),
            Some(&npm_dir),
            OCM_PROGRAM_NAMES,
            "ocm",
        );
        assert_eq!(resolution.program, npm_dir.join("ocm.cmd"));
        assert!(resolution.found);

        // Bare env override resolves through PATH when possible.
        std::fs::write(path_dir.join("opencode"), b"stub").unwrap();
        let resolution = resolve_program_with(
            Some("opencode"),
            std::slice::from_ref(&path_dir),
            None,
            OPENCODE_PROGRAM_NAMES,
            "opencode",
        );
        assert_eq!(resolution.program, path_dir.join("opencode"));
        assert!(resolution.found);

        // Bare env override not found anywhere keeps the name but is not found.
        let resolution = resolve_program_with(
            Some("missing-tool"),
            std::slice::from_ref(&other_dir),
            None,
            OPENCODE_PROGRAM_NAMES,
            "opencode",
        );
        assert_eq!(resolution.program.as_os_str(), "missing-tool");
        assert!(!resolution.found);

        // Final fallback is the bare canonical name.
        let resolution = resolve_program_with(
            None,
            std::slice::from_ref(&other_dir),
            None,
            OPENCODE_PROGRAM_NAMES,
            "opencode",
        );
        assert_eq!(resolution.program.as_os_str(), "opencode");
        assert!(!resolution.found);

        let _ = std::fs::remove_dir_all(&base);
    }

    #[test]
    fn npm_prefix_discovery_checks_appdata_and_parses_output() {
        let base = unique_temp_dir("npm-prefix");
        let appdata = base.join("appdata");
        let npm_dir = appdata.join("npm");
        std::fs::create_dir_all(&npm_dir).unwrap();

        let mut runner_called = false;
        let found = discover_npm_prefix_from(Some(&appdata), || {
            runner_called = true;
            Some("Z:\\should-not-run".to_string())
        });
        assert_eq!(found, Some(npm_dir));
        assert!(!runner_called, "existing %APPDATA%\\npm must short-circuit");

        let empty_appdata = base.join("empty-appdata");
        std::fs::create_dir_all(&empty_appdata).unwrap();
        let found = discover_npm_prefix_from(Some(&empty_appdata), || {
            Some("  /opt/npm-global  \nsecond-line\n".to_string())
        });
        assert_eq!(found, Some(PathBuf::from("/opt/npm-global")));

        assert_eq!(
            discover_npm_prefix_from(None, || Some("   \n\n".to_string())),
            None
        );
        assert_eq!(
            discover_npm_prefix_from(None, || Some("bad\nprefix".to_string())),
            Some(PathBuf::from("bad"))
        );
        assert_eq!(
            discover_npm_prefix_from(None, || Some("bad\u{0}prefix".to_string())),
            None
        );
        assert_eq!(discover_npm_prefix_from(None, || None), None);
        assert_eq!(
            parse_npm_prefix_output(&"x".repeat(MAX_PREFIX_CHARS + 1)),
            None
        );
        assert_eq!(parse_npm_prefix_output(""), None);

        let _ = std::fs::remove_dir_all(&base);
    }

    #[test]
    fn bridge_accepts_explicit_or_with_program() {
        let explicit = OcmBridge::new("C:\\tools\\ocm.exe");
        assert_eq!(explicit.program(), Path::new("C:\\tools\\ocm.exe"));
        let with = OcmBridge::with_program("ocm");
        assert_eq!(with.program(), Path::new("ocm"));
    }

    #[test]
    fn parses_semver_prefixes_for_desktop_cli_dirs() {
        assert_eq!(parse_semver_prefix("2.5.1-x64"), Some((2, 5, 1)));
        assert_eq!(parse_semver_prefix("2.10.0"), Some((2, 10, 0)));
        assert_eq!(parse_semver_prefix("10.0.3-beta.1"), Some((10, 0, 3)));
        assert_eq!(parse_semver_prefix("latest"), None);
        assert_eq!(parse_semver_prefix("2.5"), None);
        assert_eq!(parse_semver_prefix("x.2.3"), None);
    }

    #[test]
    fn selects_highest_desktop_cli_version_with_temp_dirs() {
        let base = unique_temp_dir("desktop-cli");
        let root = base.join("cli");
        assert_eq!(select_desktop_cli(&root), None);

        // Directory without the bundled CLI is ignored.
        let old = root.join("2.4.9-x64");
        std::fs::create_dir_all(&old).unwrap();
        assert_eq!(select_desktop_cli(&root), None);

        std::fs::write(old.join("opencode-cli.exe"), b"stub").unwrap();
        assert_eq!(
            select_desktop_cli(&root),
            Some(old.join("opencode-cli.exe"))
        );

        // Numeric semver ordering: 2.10.0 > 2.5.1 > 2.4.9 (not lexicographic).
        let mid = root.join("2.5.1-x64");
        let high = root.join("2.10.0-x64");
        std::fs::create_dir_all(&mid).unwrap();
        std::fs::create_dir_all(&high).unwrap();
        std::fs::write(mid.join("opencode-cli.exe"), b"stub").unwrap();
        std::fs::write(high.join("opencode-cli.exe"), b"stub").unwrap();
        assert_eq!(
            select_desktop_cli(&root),
            Some(high.join("opencode-cli.exe"))
        );

        // Non-version directory is still picked when it is the only candidate.
        let custom_root = base.join("custom-cli");
        let custom = custom_root.join("latest");
        std::fs::create_dir_all(&custom).unwrap();
        std::fs::write(custom.join("opencode-cli.exe"), b"stub").unwrap();
        assert_eq!(
            select_desktop_cli(&custom_root),
            Some(custom.join("opencode-cli.exe"))
        );

        // A bare CLI file directly under the root is not a version directory.
        let flat_root = base.join("flat-cli");
        std::fs::create_dir_all(&flat_root).unwrap();
        std::fs::write(flat_root.join("opencode-cli.exe"), b"stub").unwrap();
        assert_eq!(select_desktop_cli(&flat_root), None);

        let _ = std::fs::remove_dir_all(&base);
    }

    #[test]
    fn resolves_opencode_desktop_cli_and_known_dirs() {
        let base = unique_temp_dir("resolve-opencode");
        let path_dir = base.join("path");
        let npm_dir = base.join("npm");
        let desktop_root = base.join("cli");
        let desktop_dir = desktop_root.join("2.5.1-x64");
        let known_dir = base.join("known");
        std::fs::create_dir_all(&path_dir).unwrap();
        std::fs::create_dir_all(&npm_dir).unwrap();
        std::fs::create_dir_all(&desktop_dir).unwrap();
        std::fs::create_dir_all(&known_dir).unwrap();
        std::fs::write(desktop_dir.join("opencode-cli.exe"), b"stub").unwrap();
        std::fs::write(known_dir.join("opencode.exe"), b"stub").unwrap();

        // Desktop bundled CLI found when PATH/npm prefix are empty.
        let resolution = resolve_opencode_with(
            None,
            std::slice::from_ref(&path_dir),
            Some(&npm_dir),
            std::slice::from_ref(&desktop_root),
            std::slice::from_ref(&known_dir),
            "opencode",
        );
        assert!(resolution.found, "{resolution:?}");
        assert_eq!(resolution.program, desktop_dir.join("opencode-cli.exe"));

        // Known install directories are the last fallback before the bare name.
        let missing_desktop = base.join("missing-cli");
        let resolution = resolve_opencode_with(
            None,
            std::slice::from_ref(&path_dir),
            Some(&npm_dir),
            std::slice::from_ref(&missing_desktop),
            std::slice::from_ref(&known_dir),
            "opencode",
        );
        assert!(resolution.found, "{resolution:?}");
        assert_eq!(resolution.program, known_dir.join("opencode.exe"));

        // Explicit env override wins over the Desktop bundled CLI.
        let explicit = base.join("custom-opencode.exe");
        std::fs::write(&explicit, b"stub").unwrap();
        let resolution = resolve_opencode_with(
            Some(&format!("  {}  ", explicit.display())),
            std::slice::from_ref(&path_dir),
            Some(&npm_dir),
            std::slice::from_ref(&desktop_root),
            std::slice::from_ref(&known_dir),
            "opencode",
        );
        assert!(resolution.found);
        assert_eq!(resolution.program, explicit);

        // PATH wins over the Desktop bundled CLI.
        std::fs::write(path_dir.join("opencode.exe"), b"stub").unwrap();
        let resolution = resolve_opencode_with(
            None,
            std::slice::from_ref(&path_dir),
            Some(&npm_dir),
            std::slice::from_ref(&desktop_root),
            std::slice::from_ref(&known_dir),
            "opencode",
        );
        assert!(resolution.found);
        assert_eq!(resolution.program, path_dir.join("opencode.exe"));

        // npm global prefix (including opencode-cli.*) wins over Desktop too.
        let empty_path = base.join("empty-path");
        std::fs::create_dir_all(&empty_path).unwrap();
        std::fs::write(npm_dir.join("opencode-cli.cmd"), b"stub").unwrap();
        let resolution = resolve_opencode_with(
            None,
            std::slice::from_ref(&empty_path),
            Some(&npm_dir),
            std::slice::from_ref(&desktop_root),
            std::slice::from_ref(&known_dir),
            "opencode",
        );
        assert!(resolution.found);
        assert_eq!(resolution.program, npm_dir.join("opencode-cli.cmd"));

        // Nothing found anywhere -> bare fallback, not found.
        let resolution = resolve_opencode_with(
            None,
            std::slice::from_ref(&empty_path),
            None,
            &[],
            &[],
            "opencode",
        );
        assert!(!resolution.found);
        assert_eq!(resolution.program, PathBuf::from("opencode"));

        let _ = std::fs::remove_dir_all(&base);
    }

    #[test]
    fn detects_ocm_plugin_layouts_across_config_dirs() {
        let base = unique_temp_dir("plugin-detect");
        let empty = base.join("empty");
        std::fs::create_dir_all(&empty).unwrap();
        assert_eq!(detect_ocm_plugin_in(&[]), None);
        assert_eq!(detect_ocm_plugin_in(std::slice::from_ref(&empty)), None);

        // `.ocm-manifest.json` containing the opencode-master tool marker.
        let manifest_dir = base.join("manifest");
        std::fs::create_dir_all(&manifest_dir).unwrap();
        std::fs::write(
            manifest_dir.join(OCM_MANIFEST_FILE),
            br#"{"tool":"opencode-master","version":"0.12.0"}"#,
        )
        .unwrap();
        let detected =
            detect_ocm_plugin_in(&[empty.clone(), manifest_dir.clone()]).expect("manifest match");
        assert!(detected.contains("opencode-master"), "{detected}");
        assert!(
            detected.contains(&manifest_dir.display().to_string()),
            "{detected}"
        );

        // Manifest without the marker is ignored.
        let manifest_other = base.join("manifest-other");
        std::fs::create_dir_all(&manifest_other).unwrap();
        std::fs::write(
            manifest_other.join(OCM_MANIFEST_FILE),
            br#"{"tool":"something-else"}"#,
        )
        .unwrap();
        assert_eq!(
            detect_ocm_plugin_in(std::slice::from_ref(&manifest_other)),
            None
        );

        // `plugins/ocm` directory.
        let plugin_dir = base.join("plugin-ocm");
        std::fs::create_dir_all(plugin_dir.join("plugins").join("ocm")).unwrap();
        let detected =
            detect_ocm_plugin_in(std::slice::from_ref(&plugin_dir)).expect("plugins/ocm match");
        assert!(detected.contains("plugins"), "{detected}");

        // `plugins/ocm-*` directory (e.g. ocm-security).
        let plugin_prefixed = base.join("plugin-prefixed");
        std::fs::create_dir_all(plugin_prefixed.join("plugins").join("ocm-security")).unwrap();
        assert!(detect_ocm_plugin_in(std::slice::from_ref(&plugin_prefixed)).is_some());

        // Unrelated plugin directories do not count.
        let plugin_other = base.join("plugin-other");
        std::fs::create_dir_all(plugin_other.join("plugins").join("other")).unwrap();
        assert_eq!(
            detect_ocm_plugin_in(std::slice::from_ref(&plugin_other)),
            None
        );

        // `node_modules/opencode-master` directory.
        let module_dir = base.join("node-module");
        std::fs::create_dir_all(module_dir.join("node_modules").join("opencode-master")).unwrap();
        assert!(detect_ocm_plugin_in(std::slice::from_ref(&module_dir)).is_some());

        // `opencode.jsonc` referencing opencode-master.
        let config_dir = base.join("config-jsonc");
        std::fs::create_dir_all(&config_dir).unwrap();
        std::fs::write(
            config_dir.join("opencode.jsonc"),
            "{\n  // plugins\n  \"plugin\": [\"opencode-master\"]\n}\n",
        )
        .unwrap();
        let detected =
            detect_ocm_plugin_in(std::slice::from_ref(&config_dir)).expect("jsonc match");
        assert!(detected.contains("opencode.jsonc"), "{detected}");

        // Huge config files (>2 MiB) are skipped instead of scanned.
        let huge_dir = base.join("config-huge");
        std::fs::create_dir_all(&huge_dir).unwrap();
        let mut huge = " ".repeat(OCM_CONFIG_MAX_BYTES as usize + 16);
        huge.push_str("opencode-master");
        std::fs::write(huge_dir.join("opencode.json"), huge).unwrap();
        assert_eq!(detect_ocm_plugin_in(std::slice::from_ref(&huge_dir)), None);

        let _ = std::fs::remove_dir_all(&base);
    }
}
