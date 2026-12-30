use std::collections::BTreeSet;
use std::fs;
use std::path::{Path, PathBuf};

use anyhow::{Context, Result, bail};
use clap::ValueEnum;

use crate::fmt::{
    FmtConfig, FnParamLayout, LambdaBodyIndent, LambdaClosing, LambdaDelimIndent, TrailingComma,
};

#[derive(Debug, Clone, Copy, PartialEq, Eq, Default, ValueEnum)]
pub enum Target {
    Wasi,
    Web,
    #[default]
    #[value(alias = "llvm")]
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

    pub fn parse(s: &str) -> Result<Self> {
        match s {
            "wasi" => Ok(Self::Wasi),
            "web" => Ok(Self::Web),
            "llvm" | "native" => Ok(Self::Native),
            other => bail!(
                "unknown target `{other}` in `gob.toml` (expected `\"llvm\"`, `\"native\"`, `\"wasi\"`, or `\"web\"`)"
            ),
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum ProjectKind {
    #[default]
    Bin,
    WebFullstack,
    WebFrontend,
}

impl ProjectKind {
    pub fn parse(s: &str) -> Result<Self> {
        match s {
            "bin" | "lib" => Ok(Self::Bin),
            "web-fullstack" => Ok(Self::WebFullstack),
            "web-frontend" => Ok(Self::WebFrontend),
            other => bail!(
                "unknown package kind `{other}` in `gob.toml` (expected `\"bin\"`, `\"lib\"`, `\"web-fullstack\"`, or `\"web-frontend\"`)"
            ),
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub struct PackageConfig {
    pub name: Option<String>,
    pub version: Option<String>,
    pub edition: Option<String>,
    pub kind: ProjectKind,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct WebConfig {
    pub bind: String,
    pub client_entry: String,
    pub server_dir: String,
    pub dist_dir: String,
}

impl Default for WebConfig {
    fn default() -> Self {
        Self {
            bind: "127.0.0.1:8080".to_string(),
            client_entry: "src/client/app.gob".to_string(),
            server_dir: "src/server".to_string(),
            dist_dir: "target/web".to_string(),
        }
    }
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
    pub web: WebConfig,
    pub fmt: FmtConfig,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ResolvedConfig {
    pub package: PackageConfig,
    pub target: Target,
    pub ffi: FfiConfig,
    pub web: WebConfig,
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
pub fn parse_gob_toml(content: &str) -> Result<GobConfig> {
    let mut config = GobConfig::default();
    let mut section = String::new();
    let mut seen_sections: BTreeSet<String> = BTreeSet::new();
    let mut seen_keys: BTreeSet<(String, String)> = BTreeSet::new();

    let lines: Vec<&str> = content.lines().collect();
    let mut idx = 0usize;
    while idx < lines.len() {
        let line_no = idx + 1;
        let line = strip_comment(lines[idx]).trim();
        idx += 1;
        if line.is_empty() {
            continue;
        }
        if line.starts_with('[') {
            let Some(close) = line.find(']') else {
                bail!("gob.toml:{line_no}: unclosed section header `{line}`");
            };
            if !line[close + 1..].trim().is_empty() {
                bail!(
                    "gob.toml:{line_no}: unexpected trailing text after section header `{}`",
                    &line[..=close]
                );
            }
            let name = line[1..close].trim();
            if name.is_empty() {
                bail!("gob.toml:{line_no}: empty section header `[]`");
            }
            if !matches!(name, "package" | "build" | "ffi" | "web" | "fmt") {
                bail!(
                    "gob.toml:{line_no}: unknown section `[{name}]` (expected `[package]`, `[build]`, `[ffi]`, `[web]`, or `[fmt]`)"
                );
            }
            if !seen_sections.insert(name.to_string()) {
                bail!("gob.toml:{line_no}: duplicate section `[{name}]`");
            }
            section = name.to_string();
            continue;
        }
        let Some((raw_key, raw_val)) = line.split_once('=') else {
            bail!(
                "gob.toml:{line_no}: expected `key = value` or `[section]` header, found `{line}`"
            );
        };
        let key = raw_key.trim();
        if key.is_empty()
            || !key
                .bytes()
                .all(|b| b.is_ascii_alphanumeric() || b == b'_' || b == b'-')
        {
            bail!("gob.toml:{line_no}: invalid key name `{key}`");
        }
        if section.is_empty() {
            bail!("gob.toml:{line_no}: key `{key}` must appear inside a `[section]` header");
        }
        if !seen_keys.insert((section.clone(), key.to_string())) {
            bail!("gob.toml:{line_no}: duplicate key `{key}` in `[{section}]`");
        }

        let mut val_buf = raw_val.trim().to_string();
        if val_buf.is_empty() {
            bail!("gob.toml:{line_no}: missing value for key `{key}` in `[{section}]`");
        }
        if val_buf.starts_with('[') {
            while find_array_close(&val_buf).is_none() {
                if idx >= lines.len() {
                    bail!("gob.toml:{line_no}: unterminated array for `{key}` in `[{section}]`");
                }
                let cont_line_no = idx + 1;
                let cont = strip_comment(lines[idx]).trim();
                idx += 1;
                if cont.is_empty() {
                    continue;
                }
                if cont.starts_with('[') {
                    bail!(
                        "gob.toml:{cont_line_no}: unterminated array for `{key}` before `{cont}`"
                    );
                }
                val_buf.push(' ');
                val_buf.push_str(cont);
            }
            let close = find_array_close(&val_buf).unwrap();
            if !val_buf[close + 1..].trim().is_empty() {
                bail!("gob.toml:{line_no}: unexpected trailing text after array for `{key}`");
            }
        }

        match section.as_str() {
            "package" => match key {
                "name" => {
                    config.package.name = Some(parse_quoted_string(&val_buf, line_no, "name")?)
                }
                "version" => {
                    config.package.version =
                        Some(parse_quoted_string(&val_buf, line_no, "version")?)
                }
                "edition" => {
                    config.package.edition =
                        Some(parse_quoted_string(&val_buf, line_no, "edition")?)
                }
                "kind" => {
                    let unquoted = parse_quoted_string(&val_buf, line_no, "kind")?;
                    config.package.kind = ProjectKind::parse(&unquoted)?;
                }
                other => bail!("gob.toml:{line_no}: unknown key `{other}` in `[package]`"),
            },
            "build" => match key {
                "target" => {
                    let unquoted = parse_quoted_string(&val_buf, line_no, "target")?;
                    config.target = Some(Target::parse(&unquoted)?);
                }
                other => bail!("gob.toml:{line_no}: unknown key `{other}` in `[build]`"),
            },
            "ffi" => match key {
                "links" => config.ffi.links = parse_string_array(&val_buf, line_no, "links")?,
                "search_paths" => {
                    config.ffi.search_paths = parse_string_array(&val_buf, line_no, "search_paths")?
                }
                "c_sources" => {
                    config.ffi.c_sources = parse_string_array(&val_buf, line_no, "c_sources")?
                }
                other => bail!("gob.toml:{line_no}: unknown key `{other}` in `[ffi]`"),
            },
            "web" => match key {
                "bind" => config.web.bind = parse_quoted_string(&val_buf, line_no, "bind")?,
                "client_entry" => {
                    config.web.client_entry =
                        parse_quoted_string(&val_buf, line_no, "client_entry")?
                }
                "server_dir" => {
                    config.web.server_dir = parse_quoted_string(&val_buf, line_no, "server_dir")?
                }
                "dist_dir" => {
                    config.web.dist_dir = parse_quoted_string(&val_buf, line_no, "dist_dir")?
                }
                other => bail!("gob.toml:{line_no}: unknown key `{other}` in `[web]`"),
            },
            "fmt" => match key {
                "max_line_width" => {
                    config.fmt.max_line_width = parse_usize(&val_buf, line_no, "max_line_width")?
                }
                "colon_space_after" => {
                    config.fmt.colon_space_after =
                        parse_bool(&val_buf, line_no, "colon_space_after")?
                }
                "chain_max_calls_per_line" => {
                    config.fmt.chain_max_calls_per_line =
                        parse_usize(&val_buf, line_no, "chain_max_calls_per_line")?
                }
                "chain_first_line_max_width" => {
                    config.fmt.chain_first_line_max_width =
                        parse_usize(&val_buf, line_no, "chain_first_line_max_width")?
                }
                "lambda_body_indent" => {
                    let s = parse_quoted_string(&val_buf, line_no, "lambda_body_indent")?;
                    config.fmt.lambda_body_indent = LambdaBodyIndent::parse(&s)
                        .map_err(|e| anyhow::anyhow!("gob.toml:{line_no}: {e}"))?;
                }
                "lambda_closing" => {
                    let s = parse_quoted_string(&val_buf, line_no, "lambda_closing")?;
                    config.fmt.lambda_closing = LambdaClosing::parse(&s)
                        .map_err(|e| anyhow::anyhow!("gob.toml:{line_no}: {e}"))?;
                }
                "lambda_delim_indent" => {
                    let s = parse_quoted_string(&val_buf, line_no, "lambda_delim_indent")?;
                    config.fmt.lambda_delim_indent = LambdaDelimIndent::parse(&s)
                        .map_err(|e| anyhow::anyhow!("gob.toml:{line_no}: {e}"))?;
                }
                "fn_param_layout" => {
                    let s = parse_quoted_string(&val_buf, line_no, "fn_param_layout")?;
                    config.fmt.fn_param_layout = FnParamLayout::parse(&s)
                        .map_err(|e| anyhow::anyhow!("gob.toml:{line_no}: {e}"))?;
                }
                "trailing_comma" => {
                    let s = parse_quoted_string(&val_buf, line_no, "trailing_comma")?;
                    config.fmt.trailing_comma = TrailingComma::parse(&s)
                        .map_err(|e| anyhow::anyhow!("gob.toml:{line_no}: {e}"))?;
                }
                other => bail!("gob.toml:{line_no}: unknown key `{other}` in `[fmt]`"),
            },
            _ => unreachable!("section validated above"),
        }
    }
    Ok(config)
}

fn find_array_close(raw: &str) -> Option<usize> {
    let mut in_quotes = false;
    let mut escaped = false;
    for (i, ch) in raw.char_indices() {
        if escaped {
            escaped = false;
            continue;
        }
        match ch {
            '\\' if in_quotes => escaped = true,
            '"' => in_quotes = !in_quotes,
            ']' if !in_quotes => return Some(i),
            _ => {}
        }
    }
    None
}

fn parse_bool(raw: &str, line_no: usize, field: &str) -> Result<bool> {
    match raw.trim() {
        "true" => Ok(true),
        "false" => Ok(false),
        other => bail!("gob.toml:{line_no}: `{field}` must be a boolean (`true` or `false`), found `{other}`"),
    }
}

fn parse_usize(raw: &str, line_no: usize, field: &str) -> Result<usize> {
    let trimmed = raw.trim();
    if trimmed.is_empty() || !trimmed.bytes().all(|b| b.is_ascii_digit()) {
        bail!("gob.toml:{line_no}: `{field}` must be a non-negative integer, found `{trimmed}`");
    }
    trimmed
        .parse::<usize>()
        .map_err(|_| anyhow::anyhow!("gob.toml:{line_no}: `{field}` integer out of range: `{trimmed}`"))
}

fn parse_quoted_string(raw: &str, line_no: usize, field: &str) -> Result<String> {
    let trimmed = raw.trim();
    let mut chars = trimmed.chars();
    if chars.next() != Some('"') {
        bail!("gob.toml:{line_no}: `{field}` must be a quoted string");
    }
    let mut out = String::new();
    let mut closed = false;
    while let Some(ch) = chars.next() {
        match ch {
            '"' => {
                closed = true;
                break;
            }
            '\\' => match chars.next() {
                Some('"') => out.push('"'),
                Some('\\') => out.push('\\'),
                Some('n') => out.push('\n'),
                Some('r') => out.push('\r'),
                Some('t') => out.push('\t'),
                Some(other) => bail!("gob.toml:{line_no}: invalid escape `\\{other}` in `{field}`"),
                None => bail!("gob.toml:{line_no}: unterminated escape in `{field}`"),
            },
            other => out.push(other),
        }
    }
    if !closed {
        bail!("gob.toml:{line_no}: unterminated string in `{field}`");
    }
    if !chars.as_str().trim().is_empty() {
        bail!("gob.toml:{line_no}: unexpected trailing text after string in `{field}`");
    }
    Ok(out)
}

fn parse_string_array(raw: &str, line_no: usize, key: &str) -> Result<Vec<String>> {
    let trimmed = raw.trim();
    if !trimmed.starts_with('[') {
        bail!("gob.toml:{line_no}: `{key}` must be a string array `[...]`");
    }
    let Some(close) = find_array_close(trimmed) else {
        bail!("gob.toml:{line_no}: unterminated array for `{key}`");
    };
    if !trimmed[close + 1..].trim().is_empty() {
        bail!("gob.toml:{line_no}: unexpected trailing text after array for `{key}`");
    }
    let inner = trimmed[1..close].trim();
    if inner.is_empty() {
        return Ok(Vec::new());
    }
    let mut items = Vec::new();
    let mut chars = inner.chars().peekable();
    let mut expect_comma = false;
    while let Some(&c) = chars.peek() {
        if c.is_whitespace() {
            chars.next();
            continue;
        }
        if expect_comma {
            if c == ',' {
                chars.next();
                expect_comma = false;
                continue;
            }
            bail!("gob.toml:{line_no}: expected `,` between entries in `{key}` array");
        }
        if c == ',' {
            bail!("gob.toml:{line_no}: unexpected `,` in `{key}` array");
        }
        if c != '"' {
            bail!("gob.toml:{line_no}: expected quoted string inside `{key}` array");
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
                '\\' => match chars.next() {
                    Some('"') => s.push('"'),
                    Some('\\') => s.push('\\'),
                    Some('n') => s.push('\n'),
                    Some('r') => s.push('\r'),
                    Some('t') => s.push('\t'),
                    Some(other) => {
                        bail!("gob.toml:{line_no}: invalid escape `\\{other}` in `{key}` array")
                    }
                    None => bail!("gob.toml:{line_no}: unterminated escape in `{key}` array"),
                },
                other => s.push(other),
            }
        }
        if !closed {
            bail!("gob.toml:{line_no}: unterminated string in `{key}` array");
        }
        items.push(s);
        expect_comma = true;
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
/// 3. Default `Target::Native` (`llvm`) and empty `FfiConfig`
pub fn resolve_config(cli_target: Option<Target>, start_dir: &Path) -> Result<ResolvedConfig> {
    if let Some(config_path) = find_gob_toml(start_dir) {
        let content = fs::read_to_string(&config_path)
            .with_context(|| format!("failed to read `{}`", config_path.display()))?;
        let cfg = parse_gob_toml(&content)?;
        let target = cli_target.or(cfg.target).unwrap_or_default();
        return Ok(ResolvedConfig {
            package: cfg.package,
            target,
            ffi: cfg.ffi,
            web: cfg.web,
            config_dir: config_path.parent().map(Path::to_path_buf),
        });
    }
    Ok(ResolvedConfig {
        package: PackageConfig::default(),
        target: cli_target.unwrap_or_default(),
        ffi: FfiConfig::default(),
        web: WebConfig::default(),
        config_dir: None,
    })
}

#[allow(dead_code)]
pub fn resolve_target(cli_target: Option<Target>, start_dir: &Path) -> Result<Target> {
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
    fn cli_flag_overrides_gob_toml_and_defaults_to_llvm() {
        let dir = Path::new(".");
        assert_eq!(
            resolve_target(Some(Target::Wasi), dir).unwrap(),
            Target::Wasi
        );
        assert_eq!(resolve_target(None, dir).unwrap(), Target::Native);
        let llvm_cfg = parse_gob_toml("[build]\ntarget = \"llvm\"\n").expect("llvm target");
        assert_eq!(llvm_cfg.target, Some(Target::Native));
        let omitted_cfg = parse_gob_toml("[package]\nname = \"demo\"\n").expect("no [build]");
        assert_eq!(omitted_cfg.target, None);
        assert_eq!(omitted_cfg.package.kind, ProjectKind::Bin);
    }

    #[test]
    fn parses_web_fullstack_explicit_and_default_fields() {
        let explicit = parse_gob_toml(
            r#"
[package]
name = "counter"
version = "0.1.0"
kind = "web-fullstack"

[web]
bind = "127.0.0.1:9090"
client_entry = "client/main.gob"
server_dir = "server"
dist_dir = "out/web"
"#,
        )
        .expect("explicit web-fullstack");
        assert_eq!(explicit.package.kind, ProjectKind::WebFullstack);
        assert_eq!(explicit.web.bind, "127.0.0.1:9090");
        assert_eq!(explicit.web.client_entry, "client/main.gob");
        assert_eq!(explicit.web.server_dir, "server");
        assert_eq!(explicit.web.dist_dir, "out/web");

        let defaults = parse_gob_toml(
            r#"
[package]
name = "counter"
kind = "web-fullstack"
"#,
        )
        .expect("default web-fullstack");
        assert_eq!(defaults.package.kind, ProjectKind::WebFullstack);
        assert_eq!(defaults.web, WebConfig::default());

        assert!(parse_gob_toml("[package]\nkind = \"desktop\"\n").is_err());
    }

    #[test]
    fn parses_valid_full_manifest_with_comments_and_quoted_specials() {
        let cfg = parse_gob_toml(
            r#"
[package] # inline comment
name = "demo#app"
version = "0.1.0"
edition = "2026"

[build]
target = "wasi"

[ffi]
links = ["m", "z"]
search_paths = ["/opt/lib]x"]
c_sources = [
  "a.c",
  "b#1.c", # comment inside multiline array
]
"#,
        )
        .expect("valid full manifest");
        assert_eq!(cfg.package.name.as_deref(), Some("demo#app"));
        assert_eq!(cfg.package.version.as_deref(), Some("0.1.0"));
        assert_eq!(cfg.package.edition.as_deref(), Some("2026"));
        assert_eq!(cfg.target, Some(Target::Wasi));
        assert_eq!(cfg.ffi.search_paths, vec!["/opt/lib]x"]);
        assert_eq!(cfg.ffi.c_sources, vec!["a.c", "b#1.c"]);
    }

    #[test]
    fn rejects_malformed_gob_toml_with_line_numbers() {
        let cases = [
            ("[package\n", "unclosed section header"),
            ("[package] bogus\n", "trailing text"),
            ("[]\n", "empty section header"),
            ("[unknown]\nfoo = \"bar\"\n", "unknown section"),
            (
                "[package]\nname = \"a\"\n[package]\nversion = \"1\"\n",
                "duplicate section",
            ),
            ("[package]\nname = \"a\"\nname = \"b\"\n", "duplicate key"),
            ("[package]\nunknown = \"x\"\n", "unknown key"),
            ("just random text\n", "expected `key = value`"),
            ("name = \"a\"\n", "must appear inside a `[section]`"),
            ("[package]\nname = 123\n", "must be a quoted string"),
            ("[package]\nname = \n", "missing value"),
            ("[package]\nname = \"app\n", "unterminated string"),
            ("[package]\nname = \"app\" extra\n", "trailing text"),
            ("[ffi]\nlinks = [\n  \"m\",\n", "unterminated array"),
            (
                "[ffi]\nlinks = [\n  \"m\",\n[build]\ntarget = \"wasi\"\n",
                "unterminated array",
            ),
            ("[ffi]\nlinks = [\"m\"] extra\n", "trailing text"),
            ("[ffi]\nlinks = [\"m\" \"z\"]\n", "expected `,`"),
        ];
        for (input, expected_substr) in cases {
            let err = parse_gob_toml(input)
                .expect_err(&format!("expected error for:\n{input}"))
                .to_string();
            assert!(
                err.starts_with("gob.toml:") && err.contains(expected_substr),
                "for input {input:?}: expected `{expected_substr}`, got `{err}`"
            );
        }
    }
}
