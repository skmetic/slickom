//! The config file: default options, and named profiles.
//!
//! The file is TOML. Its keys are the long command-line option names; a
//! `[profile.NAME]` table holds the options for `--profile NAME`:
//!
//! ```toml
//! timestamps = true
//!
//! [profile.joan]
//! device = "/dev/cu.usbserial-1410"
//! words = "~/joan-commands.txt"
//! ```
//!
//! The options are turned into command-line arguments and put in front of
//! the real ones, so clap checks them the same way and the command line
//! wins.

use std::path::{Path, PathBuf};

use anyhow::{Context, Result, bail};
use clap::Command;
use toml::{Table, Value};

/// Options that make no sense in the config file.
const NOT_ALLOWED: &[&str] = &["config", "profile", "list", "help", "version"];
/// Options that take a file name, where `~/` means the home directory.
const PATHS: &[&str] = &["capture", "words"];

/// `$XDG_CONFIG_HOME/slickom/config.toml`, or `~/.config/slickom/config.toml`.
pub fn default_path() -> Option<PathBuf> {
    let base = std::env::var_os("XDG_CONFIG_HOME")
        .filter(|v| !v.is_empty())
        .map(PathBuf::from)
        .or_else(|| std::env::var_os("HOME").map(|h| PathBuf::from(h).join(".config")))?;
    Some(base.join("slickom").join("config.toml"))
}

/// Read the config file. A missing file is fine unless it was named on the
/// command line.
pub fn read(explicit: Option<&Path>) -> Result<Option<(PathBuf, String)>> {
    let Some(path) = explicit.map(Path::to_path_buf).or_else(default_path) else {
        return Ok(None);
    };
    match std::fs::read_to_string(&path) {
        Ok(text) => Ok(Some((path, text))),
        Err(e) if e.kind() == std::io::ErrorKind::NotFound && explicit.is_none() => Ok(None),
        Err(e) => Err(e).with_context(|| format!("cannot read {}", path.display())),
    }
}

/// The command-line arguments that the config `text` gives, for `profile`
/// (if any). `device` is left out when `skip_device` is set, because the
/// command line names one.
pub fn args(
    text: &str,
    profile: Option<&str>,
    cmd: &Command,
    skip_device: bool,
) -> Result<Vec<String>> {
    let table: Table = text.parse().context("not valid TOML")?;
    let mut top = table.clone();
    let profiles = match top.remove("profile") {
        None => Table::new(),
        Some(Value::Table(t)) => t,
        Some(_) => bail!("`profile` must be a table: [profile.NAME]"),
    };
    let mut out = to_args(&top, cmd, skip_device).context("in the top-level options")?;
    if let Some(name) = profile {
        let Some(p) = profiles.get(name) else {
            let mut names: Vec<&str> = profiles.keys().map(String::as_str).collect();
            names.sort();
            if names.is_empty() {
                bail!("there is no profile `{name}`: the file has no profiles");
            }
            bail!(
                "there is no profile `{name}`; profiles: {}",
                names.join(", ")
            );
        };
        let Value::Table(p) = p else {
            bail!("profile `{name}` must be a table: [profile.{name}]");
        };
        out.extend(to_args(p, cmd, skip_device).with_context(|| format!("in profile `{name}`"))?);
    }
    Ok(out)
}

fn to_args(table: &Table, cmd: &Command, skip_device: bool) -> Result<Vec<String>> {
    let mut out = Vec::new();
    for (key, value) in table {
        let name = key.replace('_', "-");
        if NOT_ALLOWED.contains(&name.as_str()) {
            bail!("`{key}` cannot be set in the config file");
        }
        if name == "device" {
            if !skip_device {
                out.push("--device".to_string());
                out.push(string(key, value)?);
            }
            continue;
        }
        let Some(arg) = cmd
            .get_arguments()
            .find(|a| a.get_long() == Some(name.as_str()))
        else {
            bail!("unknown option `{key}`");
        };
        if arg.get_action().takes_values() {
            let mut v = string(key, value)?;
            if PATHS.contains(&name.as_str()) {
                v = expand_home(&v);
            }
            out.push(format!("--{name}"));
            out.push(v);
        } else {
            match value {
                Value::Boolean(true) => out.push(format!("--{name}")),
                Value::Boolean(false) => {}
                _ => bail!("`{key}` must be true or false"),
            }
        }
    }
    Ok(out)
}

fn string(key: &str, value: &Value) -> Result<String> {
    match value {
        Value::String(s) => Ok(s.clone()),
        Value::Integer(n) => Ok(n.to_string()),
        _ => bail!("`{key}` must be a string or a number"),
    }
}

fn expand_home(p: &str) -> String {
    if let Some(rest) = p.strip_prefix("~/")
        && let Some(home) = std::env::var_os("HOME")
    {
        return PathBuf::from(home)
            .join(rest)
            .to_string_lossy()
            .into_owned();
    }
    p.to_string()
}
