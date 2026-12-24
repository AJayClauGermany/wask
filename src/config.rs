//! Settings: built-in defaults, overlaid by the global config file, then by
//! the `wask:` frontmatter of the root file, then of each imported file.

use crate::require::Constraint;
use crate::yaml;
use std::collections::BTreeMap;
use std::env;
use std::path::PathBuf;

#[derive(Debug, Clone, Copy, PartialEq)]
pub enum DirMode {
    /// Run scripts where wask was invoked (mask's behaviour).
    Cwd,
    /// Run scripts in the directory of the file that defines them.
    File,
}

#[derive(Debug, Clone, Copy, PartialEq)]
pub enum ContextMode {
    Ask,
    Allow,
    Deny,
}

#[derive(Debug, Clone)]
pub struct Settings {
    /// Language -> runner template, e.g. `python3 -u -c {script}`.
    pub runners: BTreeMap<String, String>,
    pub env: Vec<(String, String)>,
    /// Tool -> version constraint, checked before a command runs.
    pub requires: Vec<(String, String)>,
    /// Tool -> command that prints its version, when `--version` does not.
    pub version_commands: BTreeMap<String, String>,
    pub dir: DirMode,
    /// Give scripts the environment mask would: `$MASK`, `$MASKFILE_DIR`,
    /// empty optional arguments and names with their dashes.
    pub mask_compat: bool,
    /// Set for the commands of a maskfile, not configurable: like mask, run a
    /// block in any language by calling the program of that name.
    pub maskfile: bool,
    /// Policy for `!` dynamic context injection. Global config only.
    pub context: ContextMode,
}

impl Default for Settings {
    fn default() -> Self {
        Settings {
            runners: BTreeMap::new(),
            env: Vec::new(),
            requires: Vec::new(),
            version_commands: BTreeMap::new(),
            dir: DirMode::Cwd,
            mask_compat: false,
            maskfile: false,
            context: ContextMode::Ask,
        }
    }
}

impl Settings {
    /// Applies one flattened `key: value` setting. `trusted` is true only for
    /// the global config: a markdown file must not grant itself permissions.
    pub fn apply(&mut self, key: &str, value: &str, trusted: bool) -> Result<(), String> {
        if let Some(lang) = key.strip_prefix("runners.") {
            self.runners.insert(canonical_lang(lang), value.to_string());
        } else if let Some(name) = key.strip_prefix("env.") {
            self.env.retain(|(k, _)| k != name);
            self.env.push((name.to_string(), value.to_string()));
        } else if let Some(tool) = key.strip_prefix("requires.") {
            // Stored even when invalid, so that it stops the command instead of
            // being skipped.
            self.requires
                .retain(|(k, _)| canonical_lang(k) != canonical_lang(tool));
            let version = if value.is_empty() { "*" } else { value };
            self.requires.push((tool.to_string(), version.to_string()));
            Constraint::parse(value).map_err(|e| format!("`requires: {tool}`: {e}"))?;
        } else if let Some(tool) = key.strip_prefix("version-commands.") {
            self.version_commands
                .insert(tool.to_string(), value.to_string());
        } else if matches!(key, "runners" | "env" | "requires" | "version-commands") {
            if !value.is_empty() {
                return Err(format!("`{key}` must be a map of `name: value` lines"));
            }
        } else if key == "dir" {
            self.dir = match value {
                "cwd" => DirMode::Cwd,
                "file" => DirMode::File,
                _ => return Err(format!("`dir` must be `cwd` or `file`, got `{value}`")),
            };
        } else if key == "mask-compat" {
            self.mask_compat = yaml::parse_bool(value)
                .ok_or_else(|| format!("`mask-compat` must be true or false, got `{value}`"))?;
        } else if key == "context" {
            if !trusted {
                return Err("`context` can only be set in the global config".into());
            }
            self.context = match value {
                "ask" => ContextMode::Ask,
                "allow" => ContextMode::Allow,
                "deny" => ContextMode::Deny,
                _ => {
                    return Err(format!(
                        "`context` must be ask, allow or deny, got `{value}`"
                    ));
                }
            };
        } else if key == "prefix" || key == "section" {
            return Err(format!(
                "`{key}` says how a file is written, so it belongs in that file's \
                 frontmatter, not here"
            ));
        } else {
            return Err(format!("unknown setting `{key}`"));
        }
        Ok(())
    }

    /// The runner template for a code block language, if one is known.
    pub fn runner(&self, lang: &str) -> Option<String> {
        let name = canonical_lang(lang);
        self.custom_runner(&name)
            .or_else(|| self.maskfile.then(|| mask_runner(lang)).flatten())
            .or_else(|| builtin_runner(&name))
    }

    /// A configured runner. One that uses `{version}` only applies where
    /// `requires:` names a version of that language.
    fn custom_runner(&self, name: &str) -> Option<String> {
        let template = self.runners.get(name)?;
        if !template.contains("{version}") {
            return Some(template.clone());
        }
        let (_, version) = self
            .requires
            .iter()
            .find(|(tool, v)| canonical_lang(tool) == name && v.trim() != "*")?;
        Some(template.replace("{version}", &version.replace(' ', "")))
    }

    /// The runner that starts the tool itself, for asking its version. A `js`
    /// runner that calls `bun` says nothing about `node`.
    pub fn runner_of_tool(&self, tool: &str) -> Option<String> {
        let name = canonical_lang(tool);
        let program = match name.as_str() {
            "py" => "python",
            "js" => "node",
            "rb" => "ruby",
            other => other,
        };
        self.runner(tool)
            .filter(|template| {
                template.split_whitespace().any(|word| {
                    let file = word.rsplit(['/', '\\']).next().unwrap_or(word);
                    file.starts_with(program)
                })
            })
            .or_else(|| builtin_runner(&name))
    }
}

/// A runner template without its inline-source part (`-c {script}`), leaving
/// what starts the interpreter.
pub fn plain_argv(template: &str) -> Vec<String> {
    let mut argv: Vec<String> = Vec::new();
    for part in template.split_whitespace() {
        if part.contains("{script}") {
            if argv.len() > 1 && argv.last().is_some_and(|a| a.starts_with(['-', '/'])) {
                argv.pop();
            }
        } else if !part.contains("{file}") {
            argv.push(part.to_string());
        }
    }
    argv
}

/// Whether a program can be started by this name (or path).
pub fn on_path(program: &str) -> bool {
    let is_program = |path: PathBuf| {
        path.is_file() || cfg!(windows) && path.with_added_extension("exe").is_file()
    };
    if program.contains(['/', '\\']) {
        return is_program(PathBuf::from(program));
    }
    env::var_os("PATH")
        .is_some_and(|paths| env::split_paths(&paths).any(|dir| is_program(dir.join(program))))
}

pub fn canonical_lang(lang: &str) -> String {
    match lang.to_ascii_lowercase().as_str() {
        "javascript" | "node" | "nodejs" => "js".into(),
        "python" | "python3" => "py".into(),
        "ruby" => "rb".into(),
        "pwsh" | "ps1" => "powershell".into(),
        "batch" | "bat" => "cmd".into(),
        other => other.to_string(),
    }
}

/// Where mask picks a different program than wask: `python` rather than
/// `python3`, and `<lang> -c` for any language it does not know.
fn mask_runner(lang: &str) -> Option<String> {
    let program = match lang {
        "py" | "python" => "python",
        _ if builtin_runner(&canonical_lang(lang)).is_some() => return None,
        "" => return None,
        other => other,
    };
    on_path(program).then(|| format!("{program} -c {{script}}"))
}

pub fn is_windows_lang(lang: &str) -> bool {
    matches!(canonical_lang(lang).as_str(), "powershell" | "cmd")
}

fn builtin_runner(lang: &str) -> Option<String> {
    let template = match lang {
        "sh" | "bash" | "zsh" | "fish" | "dash" | "ksh" => {
            return Some(format!("{lang} -c {{script}}"));
        }
        "js" => "node -e {script}",
        "py" if cfg!(windows) => "python -c {script}",
        "py" => "python3 -c {script}",
        "rb" => "ruby -e {script}",
        "php" => "php -r {script}",
        "lua" => "lua -e {script}",
        "powershell" if cfg!(windows) => "powershell -c {script}",
        "powershell" => "pwsh -c {script}",
        "cmd" => "cmd /c {script}",
        "swift" => "swift {file}",
        _ => return None,
    };
    Some(template.to_string())
}

/// `$WASK_CONFIG`, else `$XDG_CONFIG_HOME/wask/config.yaml`, else
/// `~/.config/wask/config.yaml`.
pub fn config_path() -> Option<PathBuf> {
    let var = |name: &str| {
        env::var_os(name)
            .filter(|v| !v.is_empty())
            .map(PathBuf::from)
    };
    if let Some(path) = var("WASK_CONFIG") {
        return Some(path);
    }
    let base = var("XDG_CONFIG_HOME").or_else(|| home_dir().map(|h| h.join(".config")))?;
    Some(base.join("wask").join("config.yaml"))
}

pub fn home_dir() -> Option<PathBuf> {
    ["HOME", "USERPROFILE"]
        .iter()
        .find_map(|name| env::var_os(name).filter(|v| !v.is_empty()))
        .map(PathBuf::from)
}

/// Approved `!` commands live next to the config file.
pub fn permissions_path() -> Option<PathBuf> {
    Some(config_path()?.with_file_name("permissions"))
}

pub fn load_global() -> Result<Settings, String> {
    let mut settings = Settings::default();
    let Some(path) = config_path() else {
        return Ok(settings);
    };
    let Ok(src) = std::fs::read_to_string(&path) else {
        return Ok(settings);
    };
    let (front, body) = yaml::split_frontmatter(&src);
    let pairs =
        yaml::parse(front.unwrap_or(body)).map_err(|e| format!("{}: {e}", path.display()))?;
    for (key, value) in pairs {
        settings
            .apply(&key, &value, true)
            .map_err(|e| format!("{}: {e}", path.display()))?;
    }
    Ok(settings)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn runners_resolve_through_aliases() {
        let mut s = Settings::default();
        assert_eq!(s.runner("bash").unwrap(), "bash -c {script}");
        assert_eq!(s.runner("JavaScript").unwrap(), "node -e {script}");
        assert!(s.runner("mermaid").is_none());
        s.apply("runners.python", "uv run python -c {script}", false)
            .unwrap();
        assert_eq!(s.runner("py").unwrap(), "uv run python -c {script}");
    }

    #[test]
    fn files_cannot_grant_themselves_context() {
        let mut s = Settings::default();
        assert!(s.apply("context", "allow", false).is_err());
        assert_eq!(s.context, ContextMode::Ask);
        s.apply("context", "allow", true).unwrap();
        assert_eq!(s.context, ContextMode::Allow);
        assert!(s.apply("nope", "1", true).is_err());
    }

    #[test]
    fn version_placeholder_needs_a_requirement() {
        let mut s = Settings::default();
        s.apply("runners.py", "uv run --python {version} python", true)
            .unwrap();
        assert_eq!(s.runner("py"), builtin_runner("py"));
        s.apply("requires.python", ">=3.11, <4", false).unwrap();
        assert_eq!(
            s.runner("python").unwrap(),
            "uv run --python >=3.11,<4 python"
        );
        // An invalid constraint is reported, and still there to fail the check.
        assert!(s.apply("requires.python", "^3", false).is_err());
        assert_eq!(s.requires, [("python".to_string(), "^3".to_string())]);
        assert!(s.apply("requires", "jq", false).is_err());
        assert!(s.apply("requires", "", false).is_ok());
    }

    #[test]
    fn plain_argv_drops_the_source() {
        assert_eq!(plain_argv("python3 -u -c {script}"), ["python3", "-u"]);
        assert_eq!(plain_argv("swift {file}"), ["swift"]);
    }
}
