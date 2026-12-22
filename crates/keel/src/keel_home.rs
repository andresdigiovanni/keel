use anyhow::{Context, Result};
use std::path::{Path, PathBuf};

/// Minimum pi version keel requires.
const PI_MIN: (u32, u32, u32) = (1, 7, 0);

/// Resolve `$KEEL_HOME` (or `~/.keel/`), creating the directory if missing.
pub fn keel_home() -> Result<PathBuf> {
    let home = match std::env::var("KEEL_HOME") {
        Ok(v) if !v.is_empty() => PathBuf::from(v),
        _ => {
            let user_home = std::env::var("HOME")
                .context("KEEL_HOME is not set and $HOME is unavailable or empty")?;
            if user_home.is_empty() {
                return Err(anyhow::anyhow!("KEEL_HOME is not set and $HOME is empty"));
            }
            PathBuf::from(user_home).join(".keel")
        }
    };
    // Steps run in other directories, where a relative path leads elsewhere.
    let home = std::path::absolute(&home)
        .with_context(|| format!("failed to resolve keel home {}", home.display()))?;
    std::fs::create_dir_all(&home)
        .with_context(|| format!("failed to create keel home at {}", home.display()))?;
    Ok(home)
}

/// Write the embedded pi extension to `<home>/ext/keel-<v>.js`, atomically,
/// and return its path. Rewrites nothing when the file already matches.
pub fn ensure_extension(home: &Path) -> Result<PathBuf> {
    let dir = home.join("ext");
    std::fs::create_dir_all(&dir).with_context(|| format!("failed to create {}", dir.display()))?;
    let version = env!("CARGO_PKG_VERSION");
    let dest = dir.join(format!("keel-{version}.js"));
    let body = include_str!("extension.js");
    if std::fs::read(&dest).is_ok_and(|current| current == body.as_bytes()) {
        return Ok(dest);
    }
    // One tmp file per writer: parallel agent steps, and other keel
    // processes, install at the same time, and a shared name lets one
    // writer rename away the file another is about to rename.
    static WRITER: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(0);
    let n = WRITER.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
    let tmp = dir.join(format!("keel-{version}.js.{}-{n}.tmp", std::process::id()));
    std::fs::write(&tmp, body).with_context(|| format!("failed to write {}", tmp.display()))?;
    std::fs::rename(&tmp, &dest)
        .with_context(|| format!("failed to rename {} into place", tmp.display()))?;
    Ok(dest)
}

/// Check the pi version: runs `pi --version` (or `pi_bin`) and fails when
/// the version is below 1.7.0. Returns the parsed version string.
pub fn pi_check(pi_bin: Option<&Path>) -> Result<String> {
    let bin = pi_bin.unwrap_or(Path::new("pi"));
    let output = std::process::Command::new(bin)
        .arg("--version")
        .output()
        .with_context(|| match pi_bin {
            None => "this workflow has agent steps, which run on pi (>= 1.7.0), and pi did not start: install it, or put it on PATH".to_string(),
            Some(bin) => format!("failed to run {}", bin.display()),
        })?;
    let v = String::from_utf8_lossy(&output.stdout).trim().to_string();
    let parsed =
        parse_version(&v).with_context(|| format!("could not parse pi version from {v:?}"))?;
    if parsed < PI_MIN {
        anyhow::bail!("pi >= 1.7.0 required, found {v}");
    }
    Ok(v)
}

/// `pi --list-models` as `provider/model` strings (header row skipped);
/// `None` when pi cannot run.
pub fn pi_models() -> Option<Vec<String>> {
    let out = std::process::Command::new("pi")
        .arg("--list-models")
        .output()
        .ok()?;
    if !out.status.success() {
        return None;
    }
    let text = String::from_utf8_lossy(&out.stdout);
    let models = text
        .lines()
        .filter_map(|line| {
            let mut cols = line.split_whitespace();
            let provider = cols.next()?;
            let model = cols.next()?;
            (provider != "provider").then(|| format!("{provider}/{model}"))
        })
        .collect();
    Some(models)
}

/// The servers pi's user config declares: a fact about the local pi, like
/// [`pi_models`], passed into validation. `Err` holds the bare error text
/// (the read or parse failure, or why no config path could be resolved);
/// validation prefixes it with `path`.
#[derive(Debug)]
pub struct PiMcp {
    pub path: PathBuf,
    pub servers: Result<Vec<String>, String>,
}

/// Read pi's MCP config at [`pi_mcp_path`] of `$PI_CODING_AGENT_DIR` and
/// `$HOME`. A missing file has no servers; a file that fails to read or
/// parse, or no resolvable path, reports the error text.
pub fn pi_mcp() -> PiMcp {
    let home = std::env::var_os("HOME");
    match pi_mcp_path(
        std::env::var_os("PI_CODING_AGENT_DIR").as_deref(),
        home.as_deref(),
    ) {
        Ok(path) => pi_mcp_at(&path),
        Err(e) => PiMcp {
            path: PathBuf::from("~/.pi/agent/mcp.json"),
            servers: Err(e),
        },
    }
}

/// Read the MCP config at `path`: the keys of its `mcpServers` object.
/// A missing file is `Ok(vec![])`; a read error or bad JSON becomes the
/// error text.
pub fn pi_mcp_at(path: &Path) -> PiMcp {
    let servers = match std::fs::read_to_string(path) {
        // No config: no servers, not an error.
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => Ok(Vec::new()),
        Err(e) => Err(e.to_string()),
        Ok(text) => serde_json::from_str::<serde_json::Value>(&text)
            .map_err(|e| e.to_string())
            .and_then(|v| match v.get("mcpServers") {
                Some(s) if s.is_object() => Ok(s
                    .as_object()
                    .expect("checked is_object")
                    .keys()
                    .cloned()
                    .collect()),
                Some(_) => Err("mcpServers must be an object".to_string()),
                None => Ok(Vec::new()),
            }),
    };
    PiMcp {
        path: path.to_path_buf(),
        servers,
    }
}

/// Where pi keeps its MCP config: `<agent_dir>/mcp.json` when
/// `PI_CODING_AGENT_DIR` is set, else `<home>/.pi/agent/mcp.json`. With
/// neither (or an empty `$HOME`) there is no path: never the cwd's
/// `./.pi/agent/mcp.json`.
pub(crate) fn pi_mcp_path(
    agent_dir: Option<&std::ffi::OsStr>,
    home: Option<&std::ffi::OsStr>,
) -> Result<PathBuf, String> {
    let dir = match (
        agent_dir.filter(|d| !d.is_empty()),
        home.filter(|h| !h.is_empty()),
    ) {
        (Some(dir), _) => PathBuf::from(dir),
        (None, Some(home)) => Path::new(home).join(".pi/agent"),
        (None, None) => {
            return Err(
                "PI_CODING_AGENT_DIR is not set and $HOME is unavailable or empty".to_string(),
            );
        }
    };
    Ok(dir.join("mcp.json"))
}

/// Parse `major.minor.patch` (extra segments/pre-release ignored).
fn parse_version(s: &str) -> Option<(u32, u32, u32)> {
    let mut parts = s.trim().split('.');
    let major = parts.next()?.parse().ok()?;
    let minor = parts.next()?.parse().ok()?;
    let patch = parts
        .next()?
        .split(|c: char| !c.is_ascii_digit())
        .next()
        .unwrap_or_default()
        .parse()
        .ok()?;
    Some((major, minor, patch))
}

#[cfg(test)]
mod tests {
    use super::{parse_version, pi_mcp_path};
    use std::ffi::OsStr;
    use std::path::PathBuf;

    #[test]
    fn parse_version_handles_plain_and_noisy_versions() {
        assert_eq!(parse_version("1.7.0"), Some((1, 7, 0)));
        assert_eq!(parse_version(" 2.3.1\n"), Some((2, 3, 1)));
        assert_eq!(parse_version("1.7.0-beta.1"), Some((1, 7, 0)));
        assert_eq!(parse_version(""), None);
        assert_eq!(parse_version("x.y.z"), None);
        assert_eq!(parse_version("1.7"), None);
    }

    #[test]
    fn pi_mcp_path_prefers_pi_coding_agent_dir_over_home() {
        assert_eq!(
            pi_mcp_path(Some(OsStr::new("/agent")), Some(OsStr::new("/home/u"))),
            Ok(PathBuf::from("/agent/mcp.json"))
        );
    }

    #[test]
    fn pi_mcp_path_falls_back_to_home_pi_agent() {
        assert_eq!(
            pi_mcp_path(None, Some(OsStr::new("/home/u"))),
            Ok(PathBuf::from("/home/u/.pi/agent/mcp.json"))
        );
    }

    #[test]
    fn pi_mcp_path_without_agent_dir_or_home_is_an_error_not_the_cwd() {
        let expected =
            Err("PI_CODING_AGENT_DIR is not set and $HOME is unavailable or empty".to_string());
        assert_eq!(pi_mcp_path(None, None), expected);
        assert_eq!(pi_mcp_path(None, Some(OsStr::new(""))), expected);
    }

    #[test]
    fn an_empty_pi_coding_agent_dir_counts_as_unset() {
        assert_eq!(
            pi_mcp_path(Some(OsStr::new("")), Some(OsStr::new("/home/u"))),
            Ok(PathBuf::from("/home/u/.pi/agent/mcp.json"))
        );
    }
}
