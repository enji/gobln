use std::fs;
use std::path::Path;

use anyhow::{Context, Result, anyhow, bail};

pub const TEMPLATE_AGENTS_MD: &str = include_str!("../../../templates/project/AGENTS.md");
pub const TEMPLATE_CLAUDE_MD: &str = include_str!("../../../templates/project/CLAUDE.md");
pub const TEMPLATE_CAUTIONS_MD: &str =
    include_str!("../../../templates/project/doc/ai/gobln-cautions.md");
pub const TEMPLATE_LANGUAGE_MD: &str =
    include_str!("../../../templates/project/doc/ai/gobln-language.md");
pub const TEMPLATE_STDLIB_MD: &str =
    include_str!("../../../templates/project/doc/ai/gobln-stdlib.md");
pub const TEMPLATE_IDIOMS_MD: &str =
    include_str!("../../../templates/project/doc/ai/gobln-idioms.md");
pub const TEMPLATE_CODING_STANDARD_MD: &str =
    include_str!("../../../templates/project/doc/ai/gobln-coding-standard.md");

pub const STARTER_MAIN_GOB: &str = r#"fn main() with(Console) {
  Console::println("Hello, gobln!");
}
"#;

pub const STARTER_GITIGNORE: &str = "/target\n/.gob-cache\n";

const AI_DOC_FILES: &[(&str, &str)] = &[
    ("AGENTS.md", TEMPLATE_AGENTS_MD),
    ("CLAUDE.md", TEMPLATE_CLAUDE_MD),
    ("doc/ai/gobln-cautions.md", TEMPLATE_CAUTIONS_MD),
    ("doc/ai/gobln-language.md", TEMPLATE_LANGUAGE_MD),
    ("doc/ai/gobln-stdlib.md", TEMPLATE_STDLIB_MD),
    ("doc/ai/gobln-idioms.md", TEMPLATE_IDIOMS_MD),
    (
        "doc/ai/gobln-coding-standard.md",
        TEMPLATE_CODING_STANDARD_MD,
    ),
];

pub fn render_gob_toml(pkg_name: &str) -> String {
    format!("[package]\nname = \"{pkg_name}\"\nversion = \"0.1.0\"\nedition = \"2026\"\n")
}

/// Validates a gobln package name for safe TOML and identifier use:
/// must start with an ASCII letter and contain only ASCII letters, digits, `-`, or `_`.
pub fn validate_package_name(name: &str) -> Result<()> {
    if name.is_empty() {
        bail!("package name cannot be empty");
    }
    let mut chars = name.chars();
    let first = chars.next().unwrap();
    if !first.is_ascii_alphabetic() {
        bail!("invalid package name `{name}`: must start with an ASCII letter (`a-z` or `A-Z`)");
    }
    if !chars.all(|c| c.is_ascii_alphanumeric() || c == '-' || c == '_') {
        bail!(
            "invalid package name `{name}`: only ASCII letters, digits, `-`, and `_` are allowed"
        );
    }
    Ok(())
}

pub fn derive_package_name(dir: &Path, override_name: Option<&str>) -> Result<String> {
    if let Some(name) = override_name {
        validate_package_name(name)?;
        return Ok(name.to_string());
    }
    let resolved = if dir.file_name().is_some() {
        dir.to_path_buf()
    } else {
        fs::canonicalize(dir)
            .or_else(|_| std::env::current_dir().map(|cwd| cwd.join(dir)))
            .with_context(|| {
                format!("failed to determine directory name for `{}`", dir.display())
            })?
    };
    let base = resolved
        .file_name()
        .and_then(|s| s.to_str())
        .ok_or_else(|| {
            anyhow!(
                "cannot derive a valid UTF-8 package name from `{}`",
                resolved.display()
            )
        })?;
    validate_package_name(base)?;
    Ok(base.to_string())
}

/// Implements `gob new <path> [--name <pkg_name>]`.
pub fn scaffold_new(path: &Path, name: Option<&str>) -> Result<String> {
    if path.exists() {
        if !path.is_dir() {
            bail!(
                "destination `{}` already exists and is not a directory",
                path.display()
            );
        }
        let mut entries = fs::read_dir(path)
            .with_context(|| format!("failed to inspect `{}`", path.display()))?;
        if entries.next().is_some() {
            bail!(
                "destination `{}` already exists and is not empty",
                path.display()
            );
        }
    }

    let pkg_name = derive_package_name(path, name)?;
    fs::create_dir_all(path.join("src")).context("failed to create `src/`")?;
    fs::create_dir_all(path.join("doc/ai")).context("failed to create `doc/ai/`")?;

    write_checked(&path.join("gob.toml"), &render_gob_toml(&pkg_name))?;
    write_checked(&path.join(".gitignore"), STARTER_GITIGNORE)?;
    write_checked(&path.join("src/main.gob"), STARTER_MAIN_GOB)?;
    for &(rel, content) in AI_DOC_FILES {
        write_checked(&path.join(rel), content)?;
    }
    Ok(pkg_name)
}

/// Implements `gob init [--name <pkg_name>] [--force]` in `dir`.
/// Non-destructive by default: refuses if `gob.toml` exists without `--force`, and NEVER overwrites `src/main.gob`.
pub fn scaffold_init(dir: &Path, name: Option<&str>, force: bool) -> Result<String> {
    let manifest = dir.join("gob.toml");
    if manifest.exists() && !force {
        bail!(
            "`gob.toml` already exists in `{}` (pass `--force` to overwrite `gob.toml` and AI docs; existing `src/main.gob` is never overwritten)",
            dir.display()
        );
    }

    let pkg_name = derive_package_name(dir, name)?;
    fs::create_dir_all(dir.join("src")).context("failed to create `src/`")?;
    fs::create_dir_all(dir.join("doc/ai")).context("failed to create `doc/ai/`")?;

    write_checked(&manifest, &render_gob_toml(&pkg_name))?;

    let gitignore = dir.join(".gitignore");
    if !gitignore.exists() {
        write_checked(&gitignore, STARTER_GITIGNORE)?;
    }

    // Never clobber an existing `src/main.gob`, even when `--force` is passed.
    let main_gob = dir.join("src/main.gob");
    if !main_gob.exists() {
        write_checked(&main_gob, STARTER_MAIN_GOB)?;
    }

    for &(rel, content) in AI_DOC_FILES {
        let dest = dir.join(rel);
        if !dest.exists() || force {
            write_checked(&dest, content)?;
        }
    }

    Ok(pkg_name)
}

fn write_checked(path: &Path, content: &str) -> Result<()> {
    if let Some(parent) = path.parent() {
        fs::create_dir_all(parent)
            .with_context(|| format!("failed to create `{}`", parent.display()))?;
    }
    fs::write(path, content).with_context(|| format!("failed to write `{}`", path.display()))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn validates_package_names() {
        assert!(validate_package_name("hello_app").is_ok());
        assert!(validate_package_name("my-app-2").is_ok());
        assert!(validate_package_name("App").is_ok());
        assert!(validate_package_name("").is_err());
        assert!(validate_package_name("123app").is_err());
        assert!(validate_package_name("-bad").is_err());
        assert!(validate_package_name("bad name").is_err());
        assert!(validate_package_name("bad\"quote").is_err());
    }

    #[test]
    fn embedded_agents_md_is_concise_and_references_ai_docs() {
        let lines: Vec<&str> = TEMPLATE_AGENTS_MD.lines().collect();
        assert!(
            lines.len() < 120,
            "templates/project/AGENTS.md should be < 120 lines, got {}",
            lines.len()
        );
        assert_eq!(
            lines[0], "# Project AI Agent Guidelines",
            "unexpected template AGENTS.md title"
        );
        for (rel, _) in AI_DOC_FILES
            .iter()
            .filter(|(rel, _)| rel.starts_with("doc/ai/"))
        {
            assert!(
                TEMPLATE_AGENTS_MD.contains(&format!("`{rel}`")),
                "templates/project/AGENTS.md must reference scaffolded `{rel}`"
            );
        }
        assert_eq!(TEMPLATE_CLAUDE_MD.trim(), "@AGENTS.md");
    }
}
