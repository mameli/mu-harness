use crate::error::CoreError;
use serde::{Deserialize, Serialize};
use std::fmt;
use std::fs;
use std::path::{Path, PathBuf};
use std::str::FromStr;
use std::sync::atomic::{AtomicU64, Ordering};
use tokio::process::Command;

#[cfg(unix)]
use std::os::unix::fs::PermissionsExt;

static SANDBOX_DIR_SEQ: AtomicU64 = AtomicU64::new(1);

const ENV_ALLOWLIST: &[&str] = &[
    "PATH",
    "LANG",
    "LC_ALL",
    "LC_CTYPE",
    "TERM",
    "COLORTERM",
    "USER",
    "LOGNAME",
    "SHELL",
    "EDITOR",
    "VISUAL",
    "PAGER",
    "TZ",
    "NO_COLOR",
    "CLICOLOR",
    "CLICOLOR_FORCE",
    "FORCE_COLOR",
    "RUST_BACKTRACE",
    "CARGO_TERM_COLOR",
];

#[derive(Debug, Clone, Copy, PartialEq, Eq, Default, Serialize, Deserialize)]
#[serde(rename_all = "kebab-case")]
pub enum SandboxMode {
    ReadOnly,
    #[default]
    Workspace,
    Unrestricted,
}

impl SandboxMode {
    pub fn as_str(&self) -> &'static str {
        match self {
            Self::ReadOnly => "read-only",
            Self::Workspace => "workspace",
            Self::Unrestricted => "unrestricted",
        }
    }
}

impl fmt::Display for SandboxMode {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(self.as_str())
    }
}

impl FromStr for SandboxMode {
    type Err = CoreError;

    fn from_str(s: &str) -> Result<Self, Self::Err> {
        match s.trim().to_ascii_lowercase().as_str() {
            "read-only" | "readonly" | "ro" => Ok(Self::ReadOnly),
            "workspace" | "ws" => Ok(Self::Workspace),
            "unrestricted" | "off" | "none" => Ok(Self::Unrestricted),
            other => Err(CoreError::Usage(format!(
                "invalid sandbox mode '{other}' (expected read-only, workspace, or unrestricted)"
            ))),
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Default, Serialize, Deserialize)]
pub struct SandboxConfig {
    #[serde(default)]
    pub mode: SandboxMode,
    #[serde(default)]
    pub network: bool,
    #[serde(default)]
    pub writable_paths: Vec<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub max_output_bytes: Option<usize>,
}

impl SandboxConfig {
    pub fn is_default(&self) -> bool {
        *self == Self::default()
    }
}

#[derive(Debug, Clone)]
pub struct SandboxPolicy {
    pub mode: SandboxMode,
    pub network: bool,
    pub cwd: PathBuf,
    pub home_dir: Option<PathBuf>,
    pub writable_paths: Vec<PathBuf>,
    pub max_output_bytes: Option<usize>,
}

impl SandboxPolicy {
    pub fn from_config(
        cfg: &SandboxConfig,
        cwd: &Path,
        mode_override: Option<SandboxMode>,
        network_override: Option<bool>,
    ) -> Result<Self, CoreError> {
        let mode = mode_override.unwrap_or(cfg.mode);
        let requested_network = network_override.unwrap_or(cfg.network);
        let network = match mode {
            SandboxMode::ReadOnly => false,
            SandboxMode::Workspace => requested_network,
            SandboxMode::Unrestricted => true,
        };

        let canonical_cwd = canonicalize_or_normalize(cwd);
        let home_dir = std::env::var("HOME")
            .ok()
            .filter(|s| !s.trim().is_empty())
            .map(|h| canonicalize_or_normalize(Path::new(&h)));

        let mut writable_paths = Vec::with_capacity(cfg.writable_paths.len());
        for raw in &cfg.writable_paths {
            let trimmed = raw.trim();
            if trimmed.is_empty() {
                continue;
            }
            let expanded = expand_tilde(trimmed, home_dir.as_deref());
            let abs = if expanded.is_absolute() {
                expanded
            } else {
                canonical_cwd.join(expanded)
            };
            writable_paths.push(canonicalize_or_normalize(&abs));
        }

        Ok(Self {
            mode,
            network,
            cwd: canonical_cwd,
            home_dir,
            writable_paths,
            max_output_bytes: cfg.max_output_bytes,
        })
    }

    pub fn unrestricted(cwd: &Path) -> Self {
        Self {
            mode: SandboxMode::Unrestricted,
            network: true,
            cwd: canonicalize_or_normalize(cwd),
            home_dir: None,
            writable_paths: Vec::new(),
            max_output_bytes: None,
        }
    }

    pub fn label(&self) -> String {
        match self.mode {
            SandboxMode::ReadOnly => "read-only".to_string(),
            SandboxMode::Workspace if self.network => "workspace+net".to_string(),
            SandboxMode::Workspace => "workspace".to_string(),
            SandboxMode::Unrestricted => "unrestricted".to_string(),
        }
    }
}

#[derive(Debug)]
pub struct SandboxSession {
    policy: SandboxPolicy,
    private_tmp: Option<PathBuf>,
    private_home: Option<PathBuf>,
    #[cfg_attr(not(target_os = "macos"), allow(dead_code))]
    seatbelt_profile: Option<String>,
    #[cfg_attr(not(target_os = "linux"), allow(dead_code))]
    bwrap_bin: Option<PathBuf>,
}

impl SandboxSession {
    pub fn new(policy: SandboxPolicy) -> Result<Self, CoreError> {
        if policy.mode == SandboxMode::Unrestricted {
            return Ok(Self {
                policy,
                private_tmp: None,
                private_home: None,
                seatbelt_profile: None,
                bwrap_bin: None,
            });
        }

        let bwrap_bin = detect_sandbox_backend()?;
        let (private_tmp, private_home) = create_private_sandbox_dirs()?;
        let seatbelt_profile = build_seatbelt_profile(&policy, &private_tmp);

        Ok(Self {
            policy,
            private_tmp: Some(private_tmp),
            private_home: Some(private_home),
            seatbelt_profile: Some(seatbelt_profile),
            bwrap_bin,
        })
    }

    pub fn unrestricted(cwd: &Path) -> Self {
        Self {
            policy: SandboxPolicy::unrestricted(cwd),
            private_tmp: None,
            private_home: None,
            seatbelt_profile: None,
            bwrap_bin: None,
        }
    }

    pub fn policy(&self) -> &SandboxPolicy {
        &self.policy
    }

    pub fn temp_dir(&self) -> Option<&Path> {
        self.private_tmp.as_deref()
    }

    /// Check whether a host-side path (e.g. `@file`, `AGENTS.md`, local `./skills`)
    /// is allowed to be read under the active sandbox policy.
    pub fn is_path_readable(&self, path: &Path) -> bool {
        if self.policy.mode == SandboxMode::Unrestricted {
            return true;
        }
        let Ok(canon) = fs::canonicalize(path) else {
            return false;
        };
        if canon.starts_with(&self.policy.cwd) {
            return true;
        }
        if let Some(ref tmp) = self.private_tmp
            && canon.starts_with(tmp)
        {
            return true;
        }
        for allowed in &self.policy.writable_paths {
            if canon.starts_with(allowed) {
                return true;
            }
        }
        false
    }

    pub fn build_bash_command(&self, command: &str, cwd: &Path) -> Result<Command, CoreError> {
        if self.policy.mode == SandboxMode::Unrestricted {
            let mut cmd = Command::new("bash");
            cmd.arg("-c").arg(command).current_dir(cwd);
            return Ok(cmd);
        }

        let private_tmp = self.private_tmp.as_deref().ok_or_else(|| {
            CoreError::Io("sandbox private temp directory is not initialized".to_string())
        })?;
        let private_home = self.private_home.as_deref().unwrap_or(private_tmp);

        #[cfg(target_os = "macos")]
        let mut cmd = {
            let profile = self.seatbelt_profile.as_deref().ok_or_else(|| {
                CoreError::Io("macOS seatbelt profile is not initialized".to_string())
            })?;
            let mut c = Command::new("/usr/bin/sandbox-exec");
            c.arg("-p")
                .arg(profile)
                .arg("--")
                .arg("/bin/bash")
                .arg("-c")
                .arg(command)
                .current_dir(cwd);
            c
        };

        #[cfg(target_os = "linux")]
        let mut cmd = {
            let bwrap = self.bwrap_bin.as_deref().ok_or_else(|| {
                CoreError::Usage(
                    "Linux sandbox requires bubblewrap (`bwrap`); install it or pass --sandbox unrestricted"
                        .to_string(),
                )
            })?;
            let args = build_bwrap_args(&self.policy, private_tmp, cwd, command);
            let mut c = Command::new(bwrap);
            c.args(&args).current_dir(cwd);
            c
        };

        #[cfg(not(any(target_os = "macos", target_os = "linux")))]
        let mut cmd: Command = {
            let _ = (command, cwd, private_tmp, private_home);
            return Err(CoreError::Usage(
                "native sandboxing is not supported on this platform; pass --sandbox unrestricted"
                    .to_string(),
            ));
        };

        #[cfg(any(target_os = "macos", target_os = "linux"))]
        {
            apply_sanitized_env(&mut cmd, cwd, private_tmp, private_home);
            Ok(cmd)
        }
    }
}

impl Drop for SandboxSession {
    fn drop(&mut self) {
        if let Some(ref home) = self.private_home {
            let _ = fs::remove_dir_all(home);
        }
        if let Some(ref dir) = self.private_tmp {
            let has_spills = fs::read_dir(dir)
                .ok()
                .map(|entries| {
                    entries.flatten().any(|e| {
                        e.file_name()
                            .to_str()
                            .is_some_and(|n| n.starts_with("mu-out-") && n.ends_with(".log"))
                    })
                })
                .unwrap_or(false);
            if !has_spills {
                let _ = fs::remove_dir_all(dir);
            }
        }
    }
}

fn detect_sandbox_backend() -> Result<Option<PathBuf>, CoreError> {
    #[cfg(target_os = "macos")]
    {
        let path = Path::new("/usr/bin/sandbox-exec");
        if path.is_file() {
            Ok(None)
        } else {
            Err(CoreError::Usage(
                "macOS sandbox backend `/usr/bin/sandbox-exec` not found; pass --sandbox unrestricted to disable sandboxing"
                    .to_string(),
            ))
        }
    }

    #[cfg(target_os = "linux")]
    {
        if let Some(bwrap) = find_in_path("bwrap") {
            Ok(Some(bwrap))
        } else {
            Err(CoreError::Usage(
                "Linux sandbox requires bubblewrap (`bwrap`) in PATH; install `bubblewrap` or pass --sandbox unrestricted"
                    .to_string(),
            ))
        }
    }

    #[cfg(not(any(target_os = "macos", target_os = "linux")))]
    {
        Err(CoreError::Usage(
            "native sandboxing is not supported on this platform; pass --sandbox unrestricted"
                .to_string(),
        ))
    }
}

#[cfg_attr(not(target_os = "linux"), allow(dead_code))]
fn find_in_path(bin: &str) -> Option<PathBuf> {
    let path_var = std::env::var_os("PATH")?;
    for dir in std::env::split_paths(&path_var) {
        let candidate = dir.join(bin);
        if candidate.is_file() {
            return Some(candidate);
        }
    }
    None
}

fn create_private_sandbox_dirs() -> Result<(PathBuf, PathBuf), CoreError> {
    let base = canonicalize_or_normalize(&std::env::temp_dir());
    let pid = std::process::id();
    let seq = SANDBOX_DIR_SEQ.fetch_add(1, Ordering::Relaxed);
    let mut rand_bytes = [0u8; 8];
    let _ = getrandom::getrandom(&mut rand_bytes);
    let rand_hex: String = rand_bytes.iter().map(|b| format!("{b:02x}")).collect();

    let dir = base.join(format!("mu-sandbox-{pid}-{seq}-{rand_hex}"));
    fs::create_dir(&dir)?;
    #[cfg(unix)]
    fs::set_permissions(&dir, fs::Permissions::from_mode(0o700))?;

    let home = dir.join("home");
    fs::create_dir(&home)?;
    #[cfg(unix)]
    fs::set_permissions(&home, fs::Permissions::from_mode(0o700))?;

    Ok((canonicalize_or_normalize(&dir), canonicalize_or_normalize(&home)))
}

#[cfg(any(target_os = "macos", target_os = "linux", test))]
fn apply_sanitized_env(cmd: &mut Command, cwd: &Path, private_tmp: &Path, private_home: &Path) {
    cmd.env_clear();
    for key in ENV_ALLOWLIST {
        if let Ok(val) = std::env::var(key) {
            cmd.env(key, val);
        }
    }
    if std::env::var_os("PATH").is_none() {
        cmd.env("PATH", "/usr/local/bin:/usr/bin:/bin:/usr/sbin:/sbin");
    }
    cmd.env("HOME", private_home);
    cmd.env("TMPDIR", private_tmp);
    cmd.env("TMP", private_tmp);
    cmd.env("TEMP", private_tmp);
    cmd.env("PWD", cwd);
}

fn expand_tilde(raw: &str, home: Option<&Path>) -> PathBuf {
    if raw == "~"
        && let Some(h) = home
    {
        return h.to_path_buf();
    }
    if let Some(rest) = raw.strip_prefix("~/")
        && let Some(h) = home
    {
        return h.join(rest);
    }
    PathBuf::from(raw)
}

fn canonicalize_or_normalize(path: &Path) -> PathBuf {
    fs::canonicalize(path).unwrap_or_else(|_| path.to_path_buf())
}

fn sbpl_escape(s: &str) -> String {
    let mut out = String::with_capacity(s.len());
    for ch in s.chars() {
        match ch {
            '\\' => out.push_str("\\\\"),
            '"' => out.push_str("\\\""),
            _ => out.push(ch),
        }
    }
    out
}

/// Build a macOS Seatbelt (SBPL) profile for `read-only` or `workspace` mode.
///
/// Seatbelt evaluates rules with last-match-wins semantics:
/// 1. Deny everything by default.
/// 2. Allow basic process execution, signals within sandbox, sysctl-read, mach-lookup.
/// 3. Allow reading system files globally, then deny personal `$HOME` (if set),
///    then explicitly re-allow `cwd`, `private_tmp`, and `writable_paths`.
/// 4. Allow writing ONLY to `/dev/null`, `/dev/zero`, `/dev/tty`, `/dev/fd/*`, `private_tmp`,
///    and (in `workspace` mode) `cwd` + `writable_paths`.
/// 5. Network is denied unless `policy.network` is true.
pub fn build_seatbelt_profile(policy: &SandboxPolicy, private_tmp: &Path) -> String {
    let mut rules = vec![
        "(version 1)".to_string(),
        "(deny default)".to_string(),
        // Process execution & basic runtime primitives
        "(allow process-exec)".to_string(),
        "(allow process-fork)".to_string(),
        "(allow signal (target same-sandbox))".to_string(),
        "(allow sysctl-read)".to_string(),
        "(allow mach-lookup)".to_string(),
        "(allow ipc-posix-shm-read-data)".to_string(),
        "(allow pseudo-tty)".to_string(),
        // Allow stat/getcwd traversal on ancestor directories
        "(allow file-read-metadata)".to_string(),
        // Read policy: allow system & root reads, block personal home, then re-allow allowed paths.
        "(allow file-read* (subpath \"/\"))".to_string(),
    ];
    if let Some(ref home) = policy.home_dir {
        let escaped_home = sbpl_escape(&home.to_string_lossy());
        rules.push(format!("(deny file-read* (subpath \"{escaped_home}\"))"));
    }

    // Re-allow reading cwd, private temp dir, and extra writable paths.
    let escaped_cwd = sbpl_escape(&policy.cwd.to_string_lossy());
    let escaped_tmp = sbpl_escape(&private_tmp.to_string_lossy());
    rules.push(format!("(allow file-read* (subpath \"{escaped_cwd}\"))"));
    rules.push(format!("(allow file-read* (subpath \"{escaped_tmp}\"))"));
    for p in &policy.writable_paths {
        let escaped = sbpl_escape(&p.to_string_lossy());
        rules.push(format!("(allow file-read* (subpath \"{escaped}\"))"));
    }

    // Write policy: always allow null/tty/fd devices and private temp dir.
    rules.push(
        "(allow file-write* (literal \"/dev/null\") (literal \"/dev/zero\") (literal \"/dev/dtracehelper\") (literal \"/dev/tty\") (regex #\"^/dev/fd/\"))".to_string(),
    );
    rules.push(format!("(allow file-write* (subpath \"{escaped_tmp}\"))"));

    if policy.mode == SandboxMode::Workspace {
        rules.push(format!("(allow file-write* (subpath \"{escaped_cwd}\"))"));
        for p in &policy.writable_paths {
            let escaped = sbpl_escape(&p.to_string_lossy());
            rules.push(format!("(allow file-write* (subpath \"{escaped}\"))"));
        }
    }

    // Network policy
    if policy.network {
        rules.push("(allow network*)".to_string());
        rules.push("(allow system-socket)".to_string());
    } else {
        rules.push("(deny network*)".to_string());
    }

    rules.join("\n")
}

/// Build Linux bubblewrap (`bwrap`) command-line arguments for `read-only` or `workspace` mode.
pub fn build_bwrap_args(
    policy: &SandboxPolicy,
    private_tmp: &Path,
    cwd: &Path,
    command: &str,
) -> Vec<String> {
    let mut args = vec![
        "--die-with-parent".to_string(),
        "--unshare-pid".to_string(),
    ];

    if !policy.network {
        args.push("--unshare-net".to_string());
    }

    // Mount root filesystem read-only
    args.extend(["--ro-bind".to_string(), "/".to_string(), "/".to_string()]);
    args.extend(["--dev".to_string(), "/dev".to_string()]);
    args.extend(["--proc".to_string(), "/proc".to_string()]);

    // Mask host /tmp and personal $HOME with empty tmpfs mounts
    args.extend(["--tmpfs".to_string(), "/tmp".to_string()]);
    if let Some(ref home) = policy.home_dir {
        let h = home.to_string_lossy().to_string();
        args.extend(["--tmpfs".to_string(), h]);
    }

    // Expose private temp dir read-write
    let tmp_str = private_tmp.to_string_lossy().to_string();
    args.extend(["--bind".to_string(), tmp_str.clone(), tmp_str]);

    // Expose cwd read-only or read-write depending on mode
    let cwd_str = policy.cwd.to_string_lossy().to_string();
    match policy.mode {
        SandboxMode::ReadOnly => {
            args.extend(["--ro-bind".to_string(), cwd_str.clone(), cwd_str]);
        }
        SandboxMode::Workspace => {
            args.extend(["--bind".to_string(), cwd_str.clone(), cwd_str]);
            for p in &policy.writable_paths {
                let p_str = p.to_string_lossy().to_string();
                args.extend(["--bind".to_string(), p_str.clone(), p_str]);
            }
        }
        SandboxMode::Unrestricted => {}
    }

    args.extend(["--chdir".to_string(), cwd.to_string_lossy().to_string()]);
    args.extend([
        "--".to_string(),
        "bash".to_string(),
        "-c".to_string(),
        command.to_string(),
    ]);
    args
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn sandbox_mode_parsing_and_display() {
        assert_eq!(SandboxMode::from_str("read-only").unwrap(), SandboxMode::ReadOnly);
        assert_eq!(SandboxMode::from_str("workspace").unwrap(), SandboxMode::Workspace);
        assert_eq!(
            SandboxMode::from_str("unrestricted").unwrap(),
            SandboxMode::Unrestricted
        );
        assert!(SandboxMode::from_str("invalid").is_err());
        assert_eq!(SandboxMode::ReadOnly.to_string(), "read-only");
        assert_eq!(SandboxMode::Workspace.to_string(), "workspace");
        assert_eq!(SandboxMode::Unrestricted.to_string(), "unrestricted");
    }

    #[test]
    fn policy_enforces_network_rules_per_mode() {
        let cfg = SandboxConfig {
            mode: SandboxMode::Workspace,
            network: true,
            writable_paths: Vec::new(),
            max_output_bytes: None,
        };
        let cwd = Path::new("/tmp");

        let ro = SandboxPolicy::from_config(&cfg, cwd, Some(SandboxMode::ReadOnly), Some(true))
            .unwrap();
        assert!(!ro.network, "read-only mode must always disable network");

        let ws_off = SandboxPolicy::from_config(&cfg, cwd, None, Some(false)).unwrap();
        assert!(!ws_off.network);

        let ws_on = SandboxPolicy::from_config(&cfg, cwd, None, None).unwrap();
        assert!(ws_on.network);

        let un = SandboxPolicy::from_config(&cfg, cwd, Some(SandboxMode::Unrestricted), Some(false))
            .unwrap();
        assert!(un.network);
    }

    #[test]
    fn seatbelt_profile_blocks_home_and_allows_cwd_and_tmp() {
        let policy = SandboxPolicy {
            mode: SandboxMode::Workspace,
            network: false,
            cwd: PathBuf::from("/Users/alice/project"),
            home_dir: Some(PathBuf::from("/Users/alice")),
            writable_paths: vec![PathBuf::from("/Users/alice/shared")],
            max_output_bytes: None,
        };
        let profile = build_seatbelt_profile(&policy, Path::new("/private/tmp/mu-sandbox-1"));
        assert!(profile.contains("(deny file-read* (subpath \"/Users/alice\"))"));
        assert!(profile.contains("(allow file-read* (subpath \"/Users/alice/project\"))"));
        assert!(profile.contains("(allow file-write* (subpath \"/Users/alice/project\"))"));
        assert!(profile.contains("(allow file-write* (subpath \"/Users/alice/shared\"))"));
        assert!(profile.contains("(allow file-write* (subpath \"/private/tmp/mu-sandbox-1\"))"));
        assert!(profile.contains("(deny network*)"));
    }

    #[test]
    fn seatbelt_read_only_omits_cwd_write_rule() {
        let policy = SandboxPolicy {
            mode: SandboxMode::ReadOnly,
            network: false,
            cwd: PathBuf::from("/Users/alice/project"),
            home_dir: Some(PathBuf::from("/Users/alice")),
            writable_paths: vec![PathBuf::from("/Users/alice/shared")],
            max_output_bytes: None,
        };
        let profile = build_seatbelt_profile(&policy, Path::new("/private/tmp/mu-sandbox-1"));
        assert!(!profile.contains("(allow file-write* (subpath \"/Users/alice/project\"))"));
        assert!(!profile.contains("(allow file-write* (subpath \"/Users/alice/shared\"))"));
        assert!(profile.contains("(allow file-write* (subpath \"/private/tmp/mu-sandbox-1\"))"));
    }

    #[test]
    fn bwrap_args_isolate_home_tmp_and_network() {
        let policy = SandboxPolicy {
            mode: SandboxMode::Workspace,
            network: false,
            cwd: PathBuf::from("/home/alice/project"),
            home_dir: Some(PathBuf::from("/home/alice")),
            writable_paths: vec![PathBuf::from("/home/alice/shared")],
            max_output_bytes: None,
        };
        let args = build_bwrap_args(
            &policy,
            Path::new("/tmp/mu-sandbox-1"),
            Path::new("/home/alice/project"),
            "echo hi",
        );
        assert!(args.contains(&"--unshare-net".to_string()));
        assert!(args.contains(&"--unshare-pid".to_string()));
        assert!(args.windows(2).any(|w| w == ["--tmpfs", "/home/alice"]));
        assert!(args.windows(2).any(|w| w == ["--tmpfs", "/tmp"]));
        assert!(args.windows(3).any(|w| w == ["--bind", "/home/alice/project", "/home/alice/project"]));
        assert!(args.windows(3).any(|w| w == ["--bind", "/home/alice/shared", "/home/alice/shared"]));
    }
}
