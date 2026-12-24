//! Turns a markdown file into a command tree.
//!
//! Headings define commands, the first blockquote (or paragraph) describes
//! them, `**OPTIONS**` lists define flags and fenced code blocks are the
//! scripts: the maskfile format. On top of that, `@path` links import other
//! markdown files (such as a `SKILL.md`) or point a command at a script file,
//! and frontmatter configures how the file is read and run.

use crate::config::{self, Settings};
use crate::model::{Arg, Command, Kind, NearMiss, Opt, Script};
use crate::yaml;
use std::fs;
use std::ops::Range;
use std::path::{Path, PathBuf};
use std::rc::Rc;

/// Imported files beyond this are almost certainly a mistake.
const MAX_FILES: usize = 64;

#[derive(Debug, Default)]
pub struct Doc {
    pub name: Option<String>,
    pub title: Option<String>,
    pub description: Option<String>,
    pub commands: Vec<Command>,
    /// Headings that look like commands but are documentation, so that asking
    /// for one can say why.
    pub near_misses: Vec<NearMiss>,
}

pub fn warn(msg: &str) {
    eprintln!("wask: warning: {msg}");
}

/// A path relative to the current directory when it is below it, for
/// messages.
pub fn relative(path: &Path) -> String {
    std::env::current_dir()
        .ok()
        .and_then(|cwd| path.strip_prefix(cwd).ok())
        .unwrap_or(path)
        .display()
        .to_string()
}

/// Info-string words that mark a code block as an example, never a script:
/// ```` ```bash example ````, rustdoc's `ignore` and `no_run`, or Runme's
/// `{ ignore=true }`.
const EXAMPLE_FLAGS: &[&str] = &["example", "ignore", "no_run", "no-run", "norun"];

/// Where commands live in a file that is not a WASK.md or maskfile.md, unless
/// its frontmatter says otherwise. `Tasks` is xc's convention.
const DEFAULT_SECTIONS: &[&str] = &["Commands", "Tasks"];

/// How a file says which of its headings are commands.
struct Rules {
    /// Only headings under the first heading with one of these names are
    /// read; `None` reads the whole file.
    section: Option<Vec<String>>,
    /// Only headings starting with this marker are commands.
    prefix: Option<String>,
    /// Whether `@file.md` links outside command headings import. In a skill
    /// that marks its commands, a link in the prose is a reference for the
    /// reader, not an import.
    prose_imports: bool,
}

impl Rules {
    /// The heading title with the marker removed, or `None` if it is unmarked.
    fn strip<'a>(&self, title: &'a str) -> Option<&'a str> {
        let Some(prefix) = &self.prefix else {
            return Some(title);
        };
        let head = title.get(..prefix.len())?;
        head.eq_ignore_ascii_case(prefix)
            .then(|| title[prefix.len()..].trim_start())
    }

    fn unmarked_reason(&self) -> String {
        let prefix = self.prefix.as_deref().unwrap_or_default();
        format!(
            "it does not start with `{prefix}`, which this file uses to mark commands \
             (`prefix: \"{prefix}\"` in its frontmatter)"
        )
    }
}

/// Loads `path` and everything it imports. `whole` forces maskfile semantics
/// (every heading can be a command) regardless of the file's name.
pub fn load(
    path: &Path,
    base: &Settings,
    whole: bool,
    seen: &mut Vec<PathBuf>,
) -> Result<Doc, String> {
    let path = path
        .canonicalize()
        .map_err(|e| format!("{}: {e}", path.display()))?;
    let src = fs::read_to_string(&path).map_err(|e| format!("{}: {e}", path.display()))?;
    seen.push(path.clone());
    if seen.len() > MAX_FILES {
        return Err(format!("more than {MAX_FILES} files imported; giving up"));
    }
    let dir = path.parent().unwrap_or(Path::new(".")).to_path_buf();
    let loc = |line: usize| format!("{}:{line}", relative(&path));

    let mut doc = Doc::default();
    let mut settings = base.clone();
    let mut section = None;
    let mut prefix = None;
    let (front, body) = yaml::split_frontmatter(&src);
    if let Some(front) = front {
        let pairs =
            yaml::parse(front).map_err(|e| format!("{}: frontmatter: {e}", path.display()))?;
        for (key, value) in pairs {
            // The skills spec keeps extensions under `metadata`; accept
            // `metadata: { wask.dir: file }` as well as a `wask:` block.
            let key = key
                .strip_prefix("metadata.")
                .filter(|rest| rest.starts_with("wask."))
                .unwrap_or(&key);
            match key {
                "name" => doc.name = Some(value),
                "description" => doc.description = Some(value),
                // How the file is read is the file's own business, so these
                // two are not settings: they are neither inherited by imports
                // nor accepted from the global config.
                "wask.section" => section = Some(value),
                "wask.prefix" => prefix = Some(value).filter(|p| !p.trim().is_empty()),
                _ => {
                    if let Some(key) = key.strip_prefix("wask.")
                        && let Err(e) = settings.apply(key, &value, false)
                    {
                        warn(&format!("{}: {e}", relative(&path)));
                    }
                }
            }
        }
    }
    let first_line = src.len() - body.len();
    let first_line = src[..first_line].matches('\n').count() + 1;

    // WASK.md and maskfile.md are task files through and through. Any other
    // file (a SKILL.md, say) is mostly prose with example snippets, so only
    // its "Commands" (or "Tasks") section is read, unless frontmatter picks
    // another section or a prefix that marks commands wherever they are.
    let file_name = path.file_name().map(|n| n.to_string_lossy().to_lowercase());
    let maskfile = whole || file_name.as_deref() == Some("maskfile.md");
    let task_file = maskfile || file_name.as_deref() == Some("wask.md");
    let rules = Rules {
        prose_imports: task_file || prefix.is_none() || section.is_some(),
        section: match section {
            Some(s) if s == "*" => None,
            Some(s) => Some(vec![s]),
            None if task_file || prefix.is_some() => None,
            None => Some(DEFAULT_SECTIONS.iter().map(|s| s.to_string()).collect()),
        },
        prefix,
    };
    settings.maskfile = maskfile;
    let pick = |blocks: &[Block], settings: &Settings| pick_block(blocks, settings, maskfile);

    let mut sections = scan(body, first_line, maskfile);
    if maskfile {
        // mask stops reading at a second title.
        let mut below = false;
        let end = sections.iter().position(|s| {
            below |= s.level > 1;
            s.level == 1 && below
        });
        for s in sections.drain(end.unwrap_or(sections.len())..) {
            if let Some((name, _)) = mask_title(&s.title)
                && pick(&s.blocks, &settings).script.is_some()
            {
                doc.near_misses.push(NearMiss {
                    name,
                    file: path.clone(),
                    line: s.line,
                    reason: "a maskfile ends at its second `#` title, and this is below it".into(),
                });
            }
        }
    }
    let sections = sections;
    let h1 = sections.iter().find(|s| s.level == 1);
    doc.title = h1.map(|s| s.title.clone());
    if doc.description.is_none() {
        doc.description = h1.and_then(|s| s.quote.clone().or_else(|| s.para.clone()));
    }

    // Which sections hold commands, and which ones' `@file.md` links import
    // at the top level (the title area, or the commands section's heading).
    let (roots, scope): (Vec<usize>, Range<usize>) = match &rules.section {
        None => {
            let roots: Vec<usize> = (0..sections.len())
                .filter(|&i| sections[i].level <= 1)
                .collect();
            (roots, 0..sections.len())
        }
        Some(names) => {
            let found = sections
                .iter()
                .position(|s| s.level > 0 && names.iter().any(|n| s.title.eq_ignore_ascii_case(n)));
            match found {
                None => (Vec::new(), 0..0),
                Some(i) => {
                    let level = sections[i].level;
                    let end = sections[i + 1..]
                        .iter()
                        .position(|s| s.level <= level)
                        .map_or(sections.len(), |p| i + 1 + p);
                    (vec![i], i + 1..end)
                }
            }
        }
    };

    let is_md = |link: &str| link.to_ascii_lowercase().ends_with(".md");
    let md_links = |s: &Section| -> Vec<PathBuf> {
        if !rules.prose_imports {
            return Vec::new();
        }
        s.links
            .iter()
            .filter(|l| is_md(l))
            .map(|l| resolve(&dir, l))
            .collect()
    };

    // What each heading in scope would be called as a command, and the nearest
    // such heading above every section.
    let mut heads: Vec<Option<(String, Vec<Arg>)>> = Vec::new();
    let mut above: Vec<Option<usize>> = Vec::new();
    let mut open: Vec<usize> = Vec::new();
    for (i, s) in sections.iter().enumerate() {
        if roots.contains(&i) || !scope.contains(&i) {
            heads.push(None);
            above.push(None);
            continue;
        }
        while open.last().is_some_and(|&o| sections[o].level >= s.level) {
            open.pop();
        }
        // `### services start` under `## services` may repeat its parents.
        let parents: Vec<&str> = open
            .iter()
            .filter_map(|&o| heads[o].as_ref())
            .flat_map(|(name, _)| name.split(' '))
            .collect();
        let head = rules.strip(&s.title).and_then(|title| match maskfile {
            true => mask_title(title).map(|(name, args)| (own_name(&name, &parents), args)),
            false => {
                let (names, args) = parse_title(title)?;
                let name = own_name(&names.join(" "), &parents);
                (!name.contains(' ')).then_some((name, args))
            }
        });
        above.push(open.last().copied());
        if head.is_some() {
            open.push(i);
        }
        heads.push(head);
    }

    let script_link = |s: &Section| {
        s.links
            .iter()
            .filter(|l| !is_md(l))
            .map(|l| resolve(&dir, l))
            .find(|p| p.is_file())
            .map(Script::File)
    };

    // ```yaml wask blocks. One under a command (or a group of them) is for
    // that command and its subcommands; anywhere else it is for the file.
    let mut configs: Vec<Vec<(usize, yaml::Pairs)>> = sections.iter().map(|_| Vec::new()).collect();
    let mut file_configs = Vec::new();
    if sections.iter().any(|s| !s.configs.is_empty()) {
        let mut parsed: Vec<Vec<(usize, yaml::Pairs)>> = Vec::new();
        for s in &sections {
            let mut own = Vec::new();
            for (line, src) in &s.configs {
                let pairs =
                    yaml::parse(src).map_err(|e| format!("{}: settings: {e}", loc(*line)))?;
                own.push((*line, pairs));
            }
            parsed.push(own);
        }
        // Any of the blocks may add the runner that makes a heading a command.
        let mut all = settings.clone();
        for (key, value) in parsed.iter().flatten().flat_map(|(_, pairs)| pairs) {
            let _ = all.apply(key, value, false);
        }
        let mut live = vec![false; sections.len()];
        for i in (0..sections.len()).rev() {
            let s = &sections[i];
            live[i] |= match heads[i] {
                Some(_) => {
                    s.links.iter().any(|l| is_md(l))
                        || pick(&s.blocks, &all).script.is_some()
                        || script_link(s).is_some()
                }
                None => !md_links(s).is_empty(),
            };
            if let (true, Some(up)) = (live[i], above[i]) {
                live[up] = true;
            }
        }
        for (i, own) in parsed.into_iter().enumerate() {
            let mut at = if heads[i].is_some() {
                Some(i)
            } else {
                above[i]
            };
            while let Some(up) = at.filter(|&at| !live[at]) {
                at = above[up];
            }
            match at {
                Some(at) => configs[at].extend(own),
                None => file_configs.extend(own),
            }
        }
    }
    let configure = |base: &Settings, configs: Vec<(usize, yaml::Pairs)>| {
        let mut settings = base.clone();
        for (line, pairs) in configs {
            for (key, value) in pairs {
                let key = key.strip_prefix("wask.").unwrap_or(&key);
                if let Err(e) = settings.apply(key, &value, false) {
                    warn(&format!("{}: {e}", loc(line)));
                }
            }
        }
        Rc::new(settings)
    };
    let settings = configure(&settings, file_configs);
    let mut own_settings: Vec<Rc<Settings>> = Vec::new();
    for (i, configs) in configs.into_iter().enumerate() {
        let base = above[i].map_or(&settings, |up| &own_settings[up]).clone();
        own_settings.push(match configs.is_empty() {
            true => base,
            false => configure(&base, configs),
        });
    }

    struct Node {
        cmd: Command,
        parent: Option<usize>,
        imports: Vec<PathBuf>,
        /// Explicitly marked with the prefix, so failing to be a command is
        /// worth a warning rather than silence.
        marked: bool,
        /// Why the code blocks it has could not be its script.
        unrunnable: Option<String>,
    }
    let mut nodes: Vec<Node> = Vec::new();
    // The node made for each section, if one was.
    let mut node_of: Vec<Option<usize>> = vec![None; sections.len()];
    let mut top_imports: Vec<PathBuf> = Vec::new();
    let mut near = |s: &Section, name: &str, reason: String| {
        doc.near_misses.push(NearMiss {
            name: name.to_string(),
            file: path.clone(),
            line: s.line,
            reason,
        });
    };

    for (i, s) in sections.iter().enumerate() {
        if roots.contains(&i) {
            top_imports.extend(md_links(s));
            continue;
        }
        if !scope.contains(&i) {
            if let (Some(name), Some(names)) = (lone_name(&s.title), &rules.section)
                && pick(&s.blocks, &settings).script.is_some()
            {
                let names: Vec<String> = names.iter().map(|n| format!("`{n}`")).collect();
                near(
                    s,
                    &name,
                    format!(
                        "in this file only headings under {} are commands",
                        names.join(" or ")
                    ),
                );
            }
            continue;
        }
        let parent = above[i].and_then(|up| node_of[up]);
        let marked = rules.prefix.is_some();
        let Some(title) = rules.strip(&s.title) else {
            // Unmarked: documentation, transparent like any prose heading.
            if let Some(name) = lone_name(&s.title)
                && pick(&s.blocks, &settings).script.is_some()
            {
                near(s, &name, rules.unmarked_reason());
            }
            match parent {
                Some(p) => nodes[p].imports.extend(md_links(s)),
                None => top_imports.extend(md_links(s)),
            }
            continue;
        };
        let Some((name, args)) = heads[i].take() else {
            if marked {
                warn(&format!(
                    "{}: `{}` is marked as a command, but `{title}` is not a command \
                     heading: a name, then (required), [optional] or [rest...] arguments",
                    loc(s.line),
                    s.title
                ));
            }
            // A prose heading: transparent, its imports land one level up.
            match parent {
                Some(p) => nodes[p].imports.extend(md_links(s)),
                None => top_imports.extend(md_links(s)),
            }
            continue;
        };
        let Picked { script, conflict } = pick(&s.blocks, &own_settings[i]);
        let script = script.or_else(|| script_link(s));
        nodes.push(Node {
            cmd: Command {
                name,
                desc: s
                    .quote
                    .clone()
                    .or_else(|| s.para.clone())
                    .unwrap_or_default(),
                args,
                options: s.opts.clone(),
                script,
                conflict,
                subs: Vec::new(),
                dir: dir.clone(),
                file: path.clone(),
                line: s.line,
                settings: own_settings[i].clone(),
            },
            parent,
            imports: s
                .links
                .iter()
                .filter(|l| is_md(l))
                .map(|l| resolve(&dir, l))
                .collect(),
            marked,
            unrunnable: unrunnable(s, &dir, maskfile),
        });
        node_of[i] = Some(nodes.len() - 1);
    }

    let mut import = |target: &Path,
                      base: &Settings,
                      doc: &mut Doc,
                      top: bool|
     -> Result<Vec<Command>, String> {
        let Ok(target) = target.canonicalize() else {
            warn(&format!(
                "{}: import not found: {}",
                relative(&path),
                relative(target)
            ));
            return Ok(Vec::new());
        };
        if seen.contains(&target) {
            return Ok(Vec::new());
        }
        let imported = load(&target, base, false, seen)?;
        if top {
            doc.name = doc.name.take().or(imported.name);
            doc.title = doc.title.take().or(imported.title);
            doc.description = doc.description.take().or(imported.description);
        }
        doc.near_misses.extend(imported.near_misses);
        Ok(imported.commands)
    };

    // Children always follow their parent, so assemble back to front.
    let mut children: Vec<Vec<Command>> = nodes.iter().map(|_| Vec::new()).collect();
    let mut top: Vec<Command> = Vec::new();
    for i in (0..nodes.len()).rev() {
        let node = nodes.pop().expect("one node per index");
        let mut cmd = node.cmd;
        cmd.subs = std::mem::take(&mut children[i]);
        cmd.subs.reverse();
        dedup(&mut cmd.subs, &path, maskfile);
        for target in &node.imports {
            cmd.subs
                .extend(import(target, &cmd.settings, &mut doc, false)?);
        }
        dedup(&mut cmd.subs, &path, false);
        if cmd.script.is_none() && cmd.subs.is_empty() {
            // A heading that is only documentation.
            if let Some(reason) = node.unrunnable {
                if node.marked {
                    warn(&format!(
                        "{}: `{}` is marked as a command, but {reason}",
                        loc(cmd.line),
                        cmd.name
                    ));
                }
                doc.near_misses.push(NearMiss {
                    name: cmd.name,
                    file: cmd.file,
                    line: cmd.line,
                    reason,
                });
            } else if node.marked {
                warn(&format!(
                    "{}: `{}` is marked as a command, but has no code block, \
                     `@script` link or subcommands",
                    loc(cmd.line),
                    cmd.name
                ));
            }
            continue;
        }
        match node.parent {
            Some(p) => children[p].push(cmd),
            None => top.push(cmd),
        }
    }
    top.reverse();
    dedup(&mut top, &path, maskfile);
    for target in &top_imports {
        top.extend(import(target, &settings, &mut doc, true)?);
    }
    dedup(&mut top, &path, false);
    doc.commands = top;
    Ok(doc)
}

/// The command name a heading would have on its own, if it reads as one.
fn lone_name(title: &str) -> Option<String> {
    let (mut names, _) = parse_title(title)?;
    (names.len() == 1).then(|| names.remove(0))
}

/// A heading's own name, without any parent commands it repeats.
fn own_name(name: &str, parents: &[&str]) -> String {
    (0..parents.len())
        .find_map(|from| {
            name.strip_prefix(&parents[from..].join(" "))?
                .strip_prefix(' ')
        })
        .unwrap_or(name)
        .to_string()
}

/// Why a heading that has code blocks or script links has no script.
fn unrunnable(s: &Section, dir: &Path, maskfile: bool) -> Option<String> {
    let missing = s
        .links
        .iter()
        .find(|l| !l.to_ascii_lowercase().ends_with(".md") && !resolve(dir, l).is_file());
    if let Some(link) = missing.filter(|_| s.blocks.is_empty()) {
        return Some(format!("its script `@{link}` was not found"));
    }
    let blocks = &s.blocks;
    if blocks.is_empty() {
        return None;
    }
    if blocks.iter().all(|b| b.example) {
        return Some("its code blocks are all marked as examples".into());
    }
    let mut langs: Vec<String> = Vec::new();
    for b in blocks.iter().filter(|b| !b.example) {
        let lang = if b.lang.is_empty() {
            "(no language)".to_string()
        } else {
            format!("`{}`", b.lang)
        };
        if !langs.contains(&lang) {
            langs.push(lang);
        }
    }
    let what = if langs.len() == 1 {
        format!("its code block is {}", langs[0])
    } else {
        format!("its code blocks are {}", langs.join(", "))
    };
    let nor = if maskfile {
        " and no program of that name is on PATH"
    } else {
        ""
    };
    Some(format!(
        "{what}, and wask has no runner for that{nor}: use a language such as `sh`, \
         `bash` or `python`, or add one under `runners:`"
    ))
}

/// Keeps one command per name: the first, or for a maskfile the last, which is
/// the one mask runs.
fn dedup(cmds: &mut Vec<Command>, path: &Path, last: bool) {
    let mut names: Vec<String> = Vec::new();
    let mut keep = |c: &Command| {
        if names.contains(&c.name) {
            warn(&format!(
                "{}: duplicate command `{}` ignored",
                relative(path),
                c.name
            ));
            return false;
        }
        names.push(c.name.clone());
        true
    };
    if last {
        cmds.reverse();
        cmds.retain(&mut keep);
        cmds.reverse();
    } else {
        cmds.retain(keep);
    }
}

fn resolve(dir: &Path, link: &str) -> PathBuf {
    if let Some(rest) = link.strip_prefix("~/")
        && let Some(home) = config::home_dir()
    {
        return home.join(rest);
    }
    dir.join(link) // `join` keeps absolute links as they are
}

struct Picked {
    script: Option<Script>,
    /// Why the script is not clear-cut: more than one block could be it.
    conflict: Option<String>,
}

/// The block that runs here, preferring ones written for this platform.
/// Blocks marked as examples never run. A maskfile runs the last candidate,
/// as mask does; anywhere else, more than one candidate is a conflict that
/// stops the command from running rather than a guess.
fn pick_block(blocks: &[Block], settings: &Settings, maskfile: bool) -> Picked {
    let usable: Vec<&Block> = blocks
        .iter()
        .filter(|b| !b.example && settings.runner(&b.lang).is_some())
        .collect();
    let native: Vec<&Block> = usable
        .iter()
        .copied()
        .filter(|b| config::is_windows_lang(&b.lang) == cfg!(windows))
        .collect();
    // Blocks for another platform are a fallback, not competing candidates.
    let competing = native.len() > 1 && !maskfile;
    let pool = if native.is_empty() { usable } else { native };
    let chosen = if maskfile { pool.last() } else { pool.first() };
    let conflict = competing.then(|| {
        format!(
            "it has {} code blocks that could be its script, and wask will not guess \
             which one to run. Mark each block that is not the script as an example: \
             ```{} example",
            pool.len(),
            pool[1].lang
        )
    });
    Picked {
        script: chosen.map(|b| Script::Inline {
            lang: b.lang.clone(),
            source: b.source.clone(),
        }),
        conflict,
    }
}

/// `name (required) [optional] [rest...]`. Backticks are ignored, so
/// `` `build (target)` `` and `` `build` (target) `` read the same.
fn parse_title(title: &str) -> Option<(Vec<String>, Vec<Arg>)> {
    let title = title.replace('`', "").replace("**", "");
    let mut names = Vec::new();
    let mut args: Vec<Arg> = Vec::new();
    for token in title.split_whitespace() {
        let inner = token
            .strip_prefix('(')
            .and_then(|t| t.strip_suffix(')'))
            .map(|t| (t, true))
            .or_else(|| {
                token
                    .strip_prefix('[')
                    .and_then(|t| t.strip_suffix(']'))
                    .map(|t| (t, false))
            });
        match inner {
            Some((inner, required)) => {
                let (name, variadic) = match inner.strip_suffix("...") {
                    Some(name) => (name, true),
                    None => (inner, false),
                };
                let valid = name.starts_with(|c: char| c.is_ascii_alphabetic() || c == '_')
                    && name
                        .chars()
                        .all(|c| c.is_ascii_alphanumeric() || c == '_' || c == '-');
                // Nothing may follow a variadic argument.
                if !valid || args.last().is_some_and(|a| a.variadic) {
                    return None;
                }
                args.push(Arg {
                    name: name.to_string(),
                    required,
                    variadic,
                });
            }
            None => {
                let valid = args.is_empty()
                    && token.starts_with(|c: char| c.is_ascii_alphanumeric() || c == '_')
                    && token
                        .chars()
                        .all(|c| c.is_ascii_alphanumeric() || "_-.:".contains(c));
                if !valid {
                    return None;
                }
                names.push(token.to_string());
            }
        }
    }
    (!names.is_empty()).then_some((names, args))
}

/// A maskfile heading: whatever comes before the first bracket is the name,
/// spaces and all, and required arguments are filled before optional ones.
fn mask_title(title: &str) -> Option<(String, Vec<Arg>)> {
    let title = title.replace('`', "").replace("**", "");
    let (name, mut rest) = title.split_at(title.find(['(', '[']).unwrap_or(title.len()));
    let mut args: Vec<Arg> = Vec::new();
    while let Some(open) = rest.find(['(', '[']) {
        let required = rest[open..].starts_with('(');
        let close = if required { ')' } else { ']' };
        let end = open + rest[open..].find(close)?;
        let inner = rest[open + 1..end].trim();
        if !inner.is_empty() {
            args.push(Arg {
                name: inner.trim_end_matches("...").to_string(),
                required,
                variadic: inner.ends_with("..."),
            });
        }
        rest = &rest[end + 1..];
    }
    args.sort_by_key(|a| !a.required);
    // Only the last argument can take whatever is left.
    let count = args.len();
    for arg in args.iter_mut().take(count.saturating_sub(1)) {
        arg.variadic = false;
    }
    let name = name.split_whitespace().collect::<Vec<_>>().join(" ");
    (!name.is_empty()).then_some((name, args))
}

#[derive(Debug, Default)]
struct Section {
    level: usize,
    title: String,
    /// Line of the heading in the file.
    line: usize,
    quote: Option<String>,
    para: Option<String>,
    blocks: Vec<Block>,
    /// ```yaml wask blocks: the line and the YAML.
    configs: Vec<(usize, String)>,
    opts: Vec<Opt>,
    links: Vec<String>,
}

#[derive(Debug)]
struct Block {
    lang: String,
    source: String,
    example: bool,
}

/// An open code fence: marker char, marker length, indent, language, and
/// whether the info string marks it as an example or as settings for wask.
pub struct Fence {
    ch: char,
    len: usize,
    indent: usize,
    pub lang: String,
    pub example: bool,
    pub config: bool,
}

impl Fence {
    pub fn open(line: &str) -> Option<Fence> {
        let text = line.trim_start();
        let ch = text.chars().next().filter(|c| *c == '`' || *c == '~')?;
        let len = text.chars().take_while(|c| *c == ch).count();
        let info = text[len..].trim();
        if len < 3 || (ch == '`' && info.contains('`')) {
            return None;
        }
        let mut words = info
            .split(|c: char| c.is_whitespace() || c == '{' || c == '}' || c == ',')
            .filter(|w| !w.is_empty());
        let lang = match info.starts_with('{') {
            true => String::new(),
            false => words.next().unwrap_or("").to_ascii_lowercase(),
        };
        let config = matches!(lang.as_str(), "yaml" | "yml") && words.clone().any(|w| w == "wask");
        // `bash example`, `bash,ignore`, `bash {.no_run}`, `sh { ignore=true }`,
        // `sh {"ignore":"true"}`.
        let example = words.any(|w| {
            let w = w.trim_start_matches('.').to_ascii_lowercase();
            let (key, value) = match w.split_once(['=', ':']) {
                Some((k, v)) => (k.trim_matches('"'), Some(v.trim_matches('"'))),
                None => (w.as_str(), None),
            };
            EXAMPLE_FLAGS.contains(&key) && value.is_none_or(|v| yaml::parse_bool(v) == Some(true))
        });
        Some(Fence {
            ch,
            len,
            indent: line.len() - text.len(),
            lang,
            example,
            config: config && !example,
        })
    }

    pub fn closes(&self, line: &str) -> bool {
        let text = line.trim();
        // Indented any deeper, it is part of the code.
        indent(line) < self.indent + 4
            && text.chars().count() >= self.len
            && text.chars().all(|c| c == self.ch)
    }

    /// A content line with the fence's own indentation removed.
    pub fn strip<'a>(&self, line: &'a str) -> &'a str {
        let lead = line.len() - line.trim_start().len();
        &line[lead.min(self.indent)..]
    }
}

/// Words like `@SKILL.md` or `@scripts/run.sh`: an `@` at the start of a word
/// followed by something that looks like a path.
pub fn at_links(line: &str) -> impl Iterator<Item = &str> {
    line.split_whitespace().filter_map(|word| {
        let word = word.trim_start_matches(['(', '[', '"', '\'', '`', '*']);
        let path = word
            .strip_prefix('@')?
            .trim_end_matches(['.', ',', ';', ':', ')', ']', '"', '\'', '`', '*']);
        (path.contains(['.', '/']) && !path.contains('@')).then_some(path)
    })
}

/// Width of the leading whitespace; a tab counts as four.
fn indent(line: &str) -> usize {
    line.chars()
        .take_while(|c| c.is_whitespace())
        .map(|c| if c == '\t' { 4 } else { 1 })
        .sum()
}

/// Undoes markdown escapes such as the `\_` some formatters write.
fn unescape(text: &str) -> String {
    let mut out = String::new();
    let mut chars = text.chars().peekable();
    while let Some(c) = chars.next() {
        if c != '\\' || !chars.peek().is_some_and(char::is_ascii_punctuation) {
            out.push(c);
        }
    }
    out
}

fn bullet(line: &str) -> Option<(usize, &str)> {
    let text = line.trim_start();
    let rest = ["* ", "- ", "+ "]
        .iter()
        .find_map(|b| text.strip_prefix(b))?;
    Some((line.len() - text.len(), rest.trim()))
}

/// Splits the body into sections, one per heading. `first_line` is the line
/// number of the body's first line in the file.
fn scan(body: &str, first_line: usize, maskfile: bool) -> Vec<Section> {
    let mut secs = vec![Section::default()];
    let mut fence: Option<(Fence, usize, Vec<&str>)> = None;
    // Inside an OPTIONS list: the indent of its top-level bullets, once known.
    let mut opts: Option<Option<usize>> = None;
    let mut comment = false;
    // The previous line, when it continues into this one.
    let mut before = Before::Blank;

    for (n, line) in body.lines().enumerate() {
        let line_no = first_line + n;
        let cur = secs.last_mut().expect("starts non-empty");
        if let Some((f, _, buf)) = &mut fence {
            if !f.closes(line) {
                buf.push(f.strip(line));
            } else if let Some((f, at, buf)) = fence.take() {
                cur.close(&f, at, &buf);
            }
            continue;
        }
        let text = line.trim();
        // Commented-out commands are not commands.
        if comment || text.starts_with("<!--") {
            comment = !text.contains("-->");
            continue;
        }
        if let Some(f) = Fence::open(line) {
            fence = Some((f, line_no, Vec::new()));
            opts = None;
            before = Before::Blank;
            continue;
        }
        let was = std::mem::replace(&mut before, Before::Blank);
        if text.is_empty() {
            continue;
        }
        if let Some(top) = &mut opts {
            if let Some((indent, item)) = bullet(line) {
                if indent <= *top.get_or_insert(indent) {
                    cur.opts.push(Opt {
                        name: unescape(item.trim_matches('`')),
                        short: None,
                        long: None,
                        kind: Kind::Bool,
                        choices: Vec::new(),
                        required: false,
                        desc: String::new(),
                    });
                } else if let Some(opt) = cur.opts.last_mut() {
                    option_property(opt, item, maskfile);
                }
                continue;
            }
            opts = None;
        }

        // Four spaces make it code, not a heading.
        let block = indent(line) < 4;
        let hashes = text.chars().take_while(|c| *c == '#').count();
        let underline = text.chars().all(|c| c == '=') || text.chars().all(|c| c == '-');
        if block && (1..=6).contains(&hashes) && text[hashes..].starts_with([' ', '\t']) {
            secs.push(Section {
                level: hashes,
                line: line_no,
                title: unescape(text[hashes..].trim().trim_end_matches('#').trim()),
                ..Section::default()
            });
        } else if let (true, true, true, Before::Para { line, title, first }) =
            (maskfile, block, underline, &was)
        {
            // An underlined heading. Only mask's own files get these: in
            // prose, `---` straight after a paragraph is usually a mistake.
            if *first {
                cur.para = None;
            }
            secs.push(Section {
                level: if text.starts_with('=') { 1 } else { 2 },
                line: *line,
                title: unescape(title),
                ..Section::default()
            });
        } else if let Some(quote) = text.strip_prefix('>') {
            let quote = quote.trim();
            before = Before::Other;
            if quote.is_empty() {
                continue;
            }
            match &mut cur.quote {
                // A maskfile may also describe a command after its script.
                None if cur.blocks.is_empty() || maskfile => {
                    cur.quote = Some(quote.to_string());
                    before = Before::Quote;
                }
                Some(whole) if was == Before::Quote => {
                    whole.push(' ');
                    whole.push_str(quote);
                    before = Before::Quote;
                }
                _ => {}
            }
        } else if text == "OPTIONS"
            || text.starts_with("**")
                && text
                    .trim_matches('*')
                    .trim_end_matches(':')
                    .eq_ignore_ascii_case("options")
        {
            opts = Some(None);
        } else {
            let links = cur.links.len();
            cur.links.extend(at_links(text).map(str::to_string));
            let plain = cur.links.len() == links && bullet(line).is_none();
            let first = plain && cur.para.is_none() && cur.blocks.is_empty();
            if first {
                cur.para = Some(text.to_string());
            }
            before = match was {
                Before::Para { line, title, first } if plain => Before::Para {
                    line,
                    title: format!("{title} {text}"),
                    first,
                },
                Before::Blank if plain && indent(line) == 0 => Before::Para {
                    line: line_no,
                    title: text.to_string(),
                    first,
                },
                _ => Before::Other,
            };
        }
    }
    // Markdown closes an open fence at the end of the file.
    if let Some((f, at, buf)) = fence {
        let cur = secs.last_mut().expect("starts non-empty");
        cur.close(&f, at, &buf);
    }
    for sec in &mut secs {
        for opt in sec
            .opts
            .iter_mut()
            .filter(|o| o.short.is_none() && o.long.is_none())
        {
            opt.long = Some(opt.name.clone());
        }
    }
    secs
}

/// What the previous line was, as far as it matters to the next one.
#[derive(PartialEq)]
enum Before {
    /// Nothing that can continue: an empty line, a heading or a code block.
    Blank,
    Quote,
    /// A paragraph, which turns into a heading when it is underlined. `first`
    /// is whether it was taken for the section's description.
    Para {
        line: usize,
        title: String,
        first: bool,
    },
    Other,
}

impl Section {
    fn close(&mut self, fence: &Fence, line: usize, lines: &[&str]) {
        let mut source = lines.join("\n");
        source.push('\n');
        if fence.config {
            self.configs.push((line, source));
        } else {
            self.blocks.push(Block {
                lang: fence.lang.clone(),
                source,
                example: fence.example,
            });
        }
    }
}

fn option_property(opt: &mut Opt, item: &str, maskfile: bool) {
    let (key, value) = match item.split_once(':') {
        Some((k, v)) => (k.trim().to_ascii_lowercase(), v.trim()),
        None => (item.trim().to_ascii_lowercase(), ""),
    };
    match key.as_str() {
        "flags" => {
            for flag in value.split([' ', ',']).filter(|f| !f.is_empty()) {
                if let Some(long) = flag.strip_prefix("--") {
                    opt.long = Some(long.to_string());
                } else if let Some(short) = flag.strip_prefix('-') {
                    opt.short = short.chars().next();
                }
            }
        }
        "type" => {
            opt.kind = match value.to_ascii_lowercase().as_str() {
                "string" => Kind::String,
                "number" => Kind::Number,
                _ => Kind::Bool,
            }
        }
        "choices" => {
            opt.choices = value
                .split(',')
                .map(|c| c.trim().to_string())
                .filter(|c| !c.is_empty())
                .collect();
            // To mask, a flag without a `type` is a boolean whatever else it says.
            if opt.kind == Kind::Bool && !maskfile {
                opt.kind = Kind::String;
            }
        }
        "desc" | "description" => opt.desc = value.to_string(),
        "required" => opt.required = value.is_empty() || yaml::parse_bool(value) == Some(true),
        _ => {}
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn titles() {
        let (names, args) = parse_title("services start (name) [port] [rest...]").unwrap();
        assert_eq!(names, ["services", "start"]);
        assert_eq!(args.len(), 3);
        assert!(args[0].required && !args[1].required && args[2].variadic);
        assert!(parse_title("Why (not) this?").is_none());
        assert!(parse_title("build (a...) (b)").is_none());
        assert_eq!(parse_title("`lint`").unwrap().0, ["lint"]);
        assert_eq!(parse_title("`lint` (dir)").unwrap().1[0].name, "dir");
    }

    #[test]
    fn fence_flags() {
        let open = |line: &str| Fence::open(line).map(|f| (f.lang, f.example));
        assert_eq!(open("```bash"), Some(("bash".into(), false)));
        assert_eq!(open("```bash example"), Some(("bash".into(), true)));
        assert_eq!(open("```rust,ignore"), Some(("rust".into(), true)));
        assert_eq!(open("~~~sh {.no_run}"), Some(("sh".into(), true)));
        assert_eq!(open("```sh title=\"example\""), Some(("sh".into(), false)));
        assert_eq!(open("```{example}"), Some((String::new(), true)));
        assert_eq!(open("```sh { ignore=true }"), Some(("sh".into(), true)));
        assert_eq!(
            open("```sh {\"ignore\":\"false\"}"),
            Some(("sh".into(), false))
        );
    }

    #[test]
    fn prefix_rules() {
        let rules = Rules {
            section: None,
            prefix: Some("task:".into()),
            prose_imports: false,
        };
        assert_eq!(rules.strip("task: build (x)"), Some("build (x)"));
        assert_eq!(rules.strip("Task:build"), Some("build"));
        assert_eq!(rules.strip("Building"), None);
        let ticks = Rules {
            section: None,
            prefix: Some("`".into()),
            prose_imports: false,
        };
        assert_eq!(
            parse_title(ticks.strip("`build` [x]").unwrap()).unwrap().0,
            ["build"]
        );
    }

    #[test]
    fn scans_sections() {
        let secs = scan(
            "# Title\n\nIntro with @SKILL.md link.\n\n## serve (dir)\n\n> Serve files\n\n\
             **OPTIONS**\n* port\n    * flags: -p --port\n    * type: number\n    * required\n\
             * watch\n\n~~~bash\necho \"## not a heading\"\n~~~\n\n```sh example\nwask serve\n```\n",
            3,
            false,
        );
        assert_eq!(secs.len(), 3);
        assert_eq!(secs[1].links, ["SKILL.md"]);
        let serve = &secs[2];
        assert_eq!(serve.quote.as_deref(), Some("Serve files"));
        assert_eq!((serve.line, serve.blocks[0].lang.as_str()), (7, "bash"));
        assert!(!serve.blocks[0].example && serve.blocks[1].example);
        assert_eq!(serve.opts.len(), 2);
        assert_eq!(serve.opts[0].short, Some('p'));
        assert!(serve.opts[0].required && serve.opts[0].kind == Kind::Number);
        assert_eq!(serve.opts[1].long.as_deref(), Some("watch"));
    }

    #[test]
    fn scan_skips_comments_and_indented_code() {
        let src = "\
## one
<!-- kept for
## old
~~~sh
echo old
~~~
-->
> First line
> and second

    # not a heading

~~~~sh
cat <<X
    ~~~~
X
~~~~
Two
---
```yaml wask
dir: file
```
```sh
echo open";
        let secs = scan(src, 1, true);
        let titles: Vec<&str> = secs.iter().map(|s| s.title.as_str()).collect();
        assert_eq!(titles, ["", "one", "Two"]);
        assert_eq!(secs[1].quote.as_deref(), Some("First line and second"));
        assert_eq!(secs[1].blocks[0].source, "cat <<X\n    ~~~~\nX\n");
        assert_eq!((secs[2].level, secs[2].line), (2, 18));
        assert_eq!(secs[2].configs, [(20, "dir: file\n".to_string())]);
        assert_eq!(secs[2].blocks[0].source, "echo open\n");
        // Elsewhere `---` after a paragraph stays a divider.
        assert_eq!(scan("Two\n---\n", 1, false).len(), 1);
    }

    #[test]
    fn mask_titles() {
        let (name, args) = mask_title("run all [opt] (file name) (my-arg)").unwrap();
        assert_eq!(name, "run all");
        let args: Vec<_> = args.iter().map(|a| (a.name.as_str(), a.required)).collect();
        assert_eq!(
            args,
            [("file name", true), ("my-arg", true), ("opt", false)]
        );
        assert_eq!(mask_title("do_it!").unwrap().0, "do_it!");
        assert!(mask_title("(only) [args]").is_none());
        assert_eq!(own_name("services start db", &["services", "start"]), "db");
        assert_eq!(own_name("start db", &["services", "start"]), "db");
        assert_eq!(own_name("services", &["services"]), "services");
        assert_eq!(own_name("test-all", &["test"]), "test-all");
        assert_eq!(
            unescape("(test\\_case) \\[x\\] a\\b"),
            "(test_case) [x] a\\b"
        );
    }

    #[test]
    fn at_link_words() {
        let found: Vec<&str> =
            at_links("See @docs/a.md, (@b.sh) not @mention or me@x.org").collect();
        assert_eq!(found, ["docs/a.md", "b.sh"]);
    }
}
