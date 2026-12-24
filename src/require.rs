//! `requires:`: the tools, and versions of them, a command needs. Checked just
//! before the command runs, so a missing or old tool is reported as that
//! instead of as whatever error the script would have hit.

use crate::config::{DirMode, Settings, on_path, plain_argv};
use crate::model;
use std::process::{Child, Command, Stdio};

#[derive(Debug, Clone, Copy, PartialEq)]
enum Op {
    Is,
    AtLeast,
    Above,
    AtMost,
    Below,
}

/// `>=3.11`, `3.12`, `>=20, <23`; `*` (or nothing) accepts any version.
#[derive(Debug, PartialEq)]
pub struct Constraint(Vec<(Op, Vec<u64>)>);

impl Constraint {
    pub fn parse(text: &str) -> Result<Constraint, String> {
        let mut parts = Vec::new();
        for part in text.split(',').map(str::trim) {
            if part.is_empty() || part == "*" {
                continue;
            }
            let (op, version) = [
                (">=", Op::AtLeast),
                ("<=", Op::AtMost),
                ("==", Op::Is),
                (">", Op::Above),
                ("<", Op::Below),
                ("=", Op::Is),
                ("", Op::Is),
            ]
            .iter()
            .find_map(|(sign, op)| part.strip_prefix(sign).map(|v| (*op, v.trim())))
            .expect("the empty sign always matches");
            let digits = version.strip_prefix('v').unwrap_or(version);
            let digits = digits
                .strip_suffix(".x")
                .or_else(|| digits.strip_suffix(".*"))
                .unwrap_or(digits);
            let numbers: Result<Vec<u64>, _> = digits.split('.').map(str::parse).collect();
            let numbers = numbers.map_err(|_| {
                format!(
                    "`{part}` is not a version: use `3.12` (any 3.12), `>=3.11`, \
                     `>=3.11, <4` or `*`"
                )
            })?;
            parts.push((op, numbers));
        }
        Ok(Constraint(parts))
    }

    /// Compares only as many components as the constraint names, so `3.12` and
    /// `<=3.12` both accept 3.12.7.
    fn accepts(&self, found: &[u64]) -> bool {
        self.0.iter().all(|(op, wanted)| {
            let mut found = found.to_vec();
            found.resize(wanted.len(), 0);
            match op {
                Op::Is => found == *wanted,
                Op::AtLeast => found >= *wanted,
                Op::Above => found > *wanted,
                Op::AtMost => found <= *wanted,
                Op::Below => found < *wanted,
            }
        })
    }
}

/// The first dotted number in the text (`Python 3.12.1`, `go1.22`), else the
/// first number at all (`less 590`).
fn find_version(text: &str) -> Option<Vec<u64>> {
    let mut first = None;
    for word in text.split(|c: char| !c.is_ascii_digit() && c != '.') {
        let numbers: Vec<u64> = word.split('.').map_while(|n| n.parse().ok()).collect();
        if numbers.len() > 1 {
            return Some(numbers);
        }
        if first.is_none() && !numbers.is_empty() {
            first = Some(numbers);
        }
    }
    first
}

/// The command that prints a tool's version: from `version-commands:`, else
/// whatever this file's runner for that language runs (so `uv run python` is
/// asked, not the system's python), else `<tool> --version`.
fn version_argv(tool: &str, settings: &Settings) -> Vec<String> {
    if let Some(custom) = settings.version_commands.get(tool) {
        return custom.split_whitespace().map(str::to_string).collect();
    }
    let mut argv = settings
        .runner_of_tool(tool)
        .map(|template| plain_argv(&template))
        .unwrap_or_else(|| vec![tool.to_string()]);
    argv.push(
        match tool {
            "go" => "version",
            "java" => "-version",
            "lua" => "-v",
            _ => "--version",
        }
        .to_string(),
    );
    argv
}

/// Fails with every unmet requirement at once. Tools are looked for from where
/// the script will run, so a runner like `.venv/bin/python` means the same.
pub fn check(cmd: &model::Command) -> Result<(), String> {
    let settings = &cmd.settings;
    let dir = (settings.dir == DirMode::File).then_some(&cmd.dir);
    let mut unmet: Vec<String> = Vec::new();
    // Started together, because some runtimes take a while to say hello.
    let mut probes: Vec<(&str, &str, Constraint, String, Child)> = Vec::new();
    for (tool, wanted) in &settings.requires {
        let constraint =
            Constraint::parse(wanted).map_err(|e| format!("`requires: {tool}`: {e}"))?;
        let argv = version_argv(tool, settings);
        let Some(program) = argv.first() else {
            return Err(format!("`version-commands: {tool}` is empty"));
        };
        let missing = format!("{tool}: `{program}` is not installed or not on PATH");
        if constraint.0.is_empty() {
            let found = match dir {
                Some(dir) if program.contains('/') => dir.join(program).is_file(),
                _ => on_path(program),
            };
            if !found {
                unmet.push(missing);
            }
            continue;
        }
        let mut probe = Command::new(program);
        if let Some(dir) = dir {
            probe.current_dir(dir);
        }
        let child = probe
            .args(&argv[1..])
            .envs(settings.env.iter().map(|(k, v)| (k, v)))
            .stdin(Stdio::null())
            .stdout(Stdio::piped())
            .stderr(Stdio::piped())
            .spawn();
        match child {
            Ok(child) => probes.push((tool, wanted, constraint, argv.join(" "), child)),
            Err(_) => unmet.push(missing),
        }
    }
    for (tool, wanted, constraint, shown, child) in probes {
        let output = child
            .wait_with_output()
            .map_err(|e| format!("failed to run `{shown}`: {e}"))?;
        let stdout = String::from_utf8_lossy(&output.stdout);
        let stderr = String::from_utf8_lossy(&output.stderr);
        if !output.status.success() {
            unmet.push(format!(
                "{tool} {wanted}: `{shown}` failed: {}",
                stderr.trim().replace('\n', "\n      ")
            ));
            continue;
        }
        // `java -version` answers on stderr.
        match find_version(&stdout).or_else(|| find_version(&stderr)) {
            Some(found) if constraint.accepts(&found) => {}
            Some(found) => {
                let found: Vec<String> = found.iter().map(u64::to_string).collect();
                unmet.push(format!(
                    "{tool} {wanted}: `{shown}` reports {}",
                    found.join(".")
                ));
            }
            None => unmet.push(format!(
                "{tool} {wanted}: `{shown}` printed no version (set the command that \
                 does under `version-commands:`)"
            )),
        }
    }
    if unmet.is_empty() {
        return Ok(());
    }
    Err(format!(
        "`{}` did not run because its requirements are not met:\n    {}",
        cmd.name,
        unmet.join("\n    ")
    ))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn constraints() {
        let ok = |c: &str, v: &[u64]| Constraint::parse(c).unwrap().accepts(v);
        assert!(ok(">=3.11", &[3, 11, 0]) && ok(">=3.11", &[4]) && !ok(">=3.11", &[3, 9, 9]));
        assert!(ok("3.12", &[3, 12, 7]) && !ok("3.12", &[3, 1]) && !ok("3.1", &[3, 12]));
        assert!(ok("=3.12.7", &[3, 12, 7]) && !ok("==3.12.7", &[3, 12, 8]));
        assert!(ok(">=20, <23", &[22, 1]) && !ok(">=20, <23", &[23, 0]));
        assert!(ok("<=3.12", &[3, 12, 7]) && !ok(">3.12", &[3, 12, 7]));
        assert!(ok("v20.x", &[20, 4]) && ok("*", &[1]) && ok("", &[1]));
        assert!(Constraint::parse("^20").is_err() && Constraint::parse("latest").is_err());
    }

    #[test]
    fn versions_in_output() {
        let find = |s| find_version(s).unwrap();
        assert_eq!(find("Python 3.13.1"), [3, 13, 1]);
        assert_eq!(find("go version go1.22.4 linux/amd64"), [1, 22, 4]);
        assert_eq!(find("v22.24.0\n"), [22, 24, 0]);
        assert_eq!(find("openjdk version \"21\" 2023-09-19"), [21]);
        assert_eq!(find("GNU bash, version 5.2.21(1)-release"), [5, 2, 21]);
        assert_eq!(find_version("unknown."), None);
    }
}
