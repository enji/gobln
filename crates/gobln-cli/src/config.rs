use std::fs;
use std::path::{Path, PathBuf};

use clap::ValueEnum;

#[derive(Debug, Clone, Copy, PartialEq, Eq, Default, ValueEnum)]
pub enum Target {
  #[default]
  Wasi,
  Web,
  Native,
}

impl Target {
  pub fn as_str(self) -> &'static str {
    match self {
      Self::Wasi => "wasi",
      Self::Web => "web",
      Self::Native => "native",
    }
  }

  pub fn parse(s: &str) -> Result<Self, String> {
    match s {
      "wasi" => Ok(Self::Wasi),
      "web" => Ok(Self::Web),
      "native" => Ok(Self::Native),
      other => Err(format!(
        "unknown target `{other}` in `gob.toml` (expected `\"wasi\"`, `\"web\"`, or `\"native\"`)"
      )),
    }
  }
}

#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub struct PackageConfig {
  pub name: Option<String>,
  pub version: Option<String>,
  pub edition: Option<String>,
}

#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub struct FfiConfig {
  pub links: Vec<String>,
  pub search_paths: Vec<String>,
  pub c_sources: Vec<String>,
}

#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub struct GobConfig {
  pub package: PackageConfig,
  pub target: Option<Target>,
  pub ffi: FfiConfig,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ResolvedConfig {
  pub package: PackageConfig,
  pub target: Target,
  pub ffi: FfiConfig,
  pub config_dir: Option<PathBuf>,
}

/// Minimal deterministic parser for project-root `gob.toml`:
/// ```toml
/// [build]
/// target = "wasi" # "wasi" | "web" | "native"
///
/// [ffi]
/// links = ["sqlite3", "z"]
/// search_paths = ["/usr/local/lib"]
/// c_sources = ["native/helper.c"]
/// ```
pub fn parse_gob_toml(content: &str) -> Result<GobConfig, String> {
  let mut config = GobConfig::default();
  let mut section = String::new();

  let lines: Vec<&str> = content.lines().collect();
  let mut idx = 0usize;
  while idx < lines.len() {
    let line_no = idx + 1;
    let line = strip_comment(lines[idx]).trim();
    idx += 1;
    if line.is_empty() {
      continue;
    }
    if line.starts_with('[') && line.ends_with(']') {
      section = line[1..line.len() - 1].trim().to_string();
      continue;
    }
    if let Some((key, val)) = line.split_once('=') {
      let key = key.trim();
      let mut val_buf = val.trim().to_string();
      if val_buf.starts_with('[') && !val_buf.ends_with(']') {
        while idx < lines.len() {
          let cont = strip_comment(lines[idx]).trim();
          idx += 1;
          if cont.is_empty() {
            continue;
          }
          val_buf.push(' ');
          val_buf.push_str(cont);
          if cont.ends_with(']') {
            break;
          }
        }
      }
      if section == "package" {
        let parse_str = |field: &str| -> Result<String, String> {
          val_buf
            .strip_prefix('"')
            .and_then(|v| v.strip_suffix('"'))
            .map(ToString::to_string)
            .ok_or_else(|| format!("gob.toml:{line_no}: `{field}` must be a quoted string"))
        };
        match key {
          "name" => config.package.name = Some(parse_str("name")?),
          "version" => config.package.version = Some(parse_str("version")?),
          "edition" => config.package.edition = Some(parse_str("edition")?),
          _ => {}
        }
      } else if section == "build" && key == "target" {
        let unquoted = val_buf
          .strip_prefix('"')
          .and_then(|v| v.strip_suffix('"'))
          .ok_or_else(|| format!("gob.toml:{line_no}: `target` must be a quoted string"))?;
        config.target = Some(Target::parse(unquoted)?);
      } else if section == "ffi" {
        match key {
          "links" => config.ffi.links = parse_string_array(&val_buf, line_no, "links")?,
          "search_paths" => config.ffi.search_paths = parse_string_array(&val_buf, line_no, "search_paths")?,
          "c_sources" => config.ffi.c_sources = parse_string_array(&val_buf, line_no, "c_sources")?,
          _ => {}
        }
      }
    }
  }
  Ok(config)
}

fn parse_string_array(raw: &str, line_no: usize, key: &str) -> Result<Vec<String>, String> {
  let inner = raw
    .trim()
    .strip_prefix('[')
    .and_then(|s| s.strip_suffix(']'))
    .ok_or_else(|| format!("gob.toml:{line_no}: `{key}` must be a string array `[...]`"))?
    .trim();
  if inner.is_empty() {
    return Ok(Vec::new());
  }
  let mut items = Vec::new();
  let mut chars = inner.chars().peekable();
  while let Some(&c) = chars.peek() {
    if c.is_whitespace() || c == ',' {
      chars.next();
      continue;
    }
    if c != '"' {
      return Err(format!("gob.toml:{line_no}: expected quoted string inside `{key}` array"));
    }
    chars.next();
    let mut s = String::new();
    let mut closed = false;
    while let Some(ch) = chars.next() {
      match ch {
        '"' => {
          closed = true;
          break;
        }
        '\\' => {
          if let Some(esc) = chars.next() {
            s.push(esc);
          }
        }
        other => s.push(other),
      }
    }
    if !closed {
      return Err(format!("gob.toml:{line_no}: unterminated string in `{key}` array"));
    }
    items.push(s);
  }
  Ok(items)
}

fn strip_comment(line: &str) -> &str {
  let mut in_quotes = false;
  let mut escaped = false;
  for (i, ch) in line.char_indices() {
    if escaped {
      escaped = false;
      continue;
    }
    match ch {
      '\\' if in_quotes => escaped = true,
      '"' => in_quotes = !in_quotes,
      '#' if !in_quotes => return &line[..i],
      _ => {}
    }
  }
  line
}

pub fn find_gob_toml(start_dir: &Path) -> Option<PathBuf> {
  let mut current = Some(start_dir);
  while let Some(dir) = current {
    let candidate = dir.join("gob.toml");
    if candidate.is_file() {
      return Some(candidate);
    }
    current = dir.parent();
  }
  None
}

/// Shared configuration resolution logic used identically by `gob build`, `gob run`, and `gob test`:
/// 1. Explicit `--target` CLI flag (overrides `[build].target`)
/// 2. Nearest ancestor `gob.toml` (`[build].target` + `[ffi]`)
/// 3. Default `Target::Wasi` and empty `FfiConfig`
pub fn resolve_config(cli_target: Option<Target>, start_dir: &Path) -> Result<ResolvedConfig, String> {
  if let Some(config_path) = find_gob_toml(start_dir) {
    let content = fs::read_to_string(&config_path).map_err(|e| format!("failed to read `{}`: {e}", config_path.display()))?;
    let cfg = parse_gob_toml(&content)?;
    let target = cli_target.or(cfg.target).unwrap_or_default();
    return Ok(ResolvedConfig {
      package: cfg.package,
      target,
      ffi: cfg.ffi,
      config_dir: config_path.parent().map(Path::to_path_buf),
    });
  }
  Ok(ResolvedConfig {
    package: PackageConfig::default(),
    target: cli_target.unwrap_or_default(),
    ffi: FfiConfig::default(),
    config_dir: None,
  })
}

#[allow(dead_code)]
pub fn resolve_target(cli_target: Option<Target>, start_dir: &Path) -> Result<Target, String> {
  Ok(resolve_config(cli_target, start_dir)?.target)
}

#[cfg(test)]
mod tests {
  use super::*;

  #[test]
  fn parses_gob_toml_targets_and_ffi() {
    let cfg = parse_gob_toml(
      r#"
[build]
target = "native" # native LLVM backend

[ffi]
links = ["m", "z"]
search_paths = ["/usr/local/lib"]
c_sources = [
  "native/foo.c",
  "native/bar.c", # comment
]
"#,
    )
    .expect("valid toml");
    assert_eq!(cfg.target, Some(Target::Native));
    assert_eq!(cfg.ffi.links, vec!["m", "z"]);
    assert_eq!(cfg.ffi.search_paths, vec!["/usr/local/lib"]);
    assert_eq!(cfg.ffi.c_sources, vec!["native/foo.c", "native/bar.c"]);

    assert!(parse_gob_toml("[build]\ntarget = \"invalid\"\n").is_err());
  }

  #[test]
  fn cli_flag_overrides_gob_toml_and_defaults_to_wasi() {
    let dir = Path::new(".");
    assert_eq!(resolve_target(Some(Target::Native), dir).unwrap(), Target::Native);
    assert_eq!(resolve_target(None, dir).unwrap(), Target::Wasi);
  }
}
