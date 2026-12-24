//! A small YAML subset, enough for skill frontmatter and the global config:
//! nested maps, plain and quoted scalars, inline and block lists, and block
//! scalars (`|`, `>`). The result is flattened to dotted keys; lists are
//! joined with ", ".

pub type Pairs = Vec<(String, String)>;

/// Splits a leading `---` frontmatter block from the rest of the document.
pub fn split_frontmatter(src: &str) -> (Option<&str>, &str) {
    let Some(rest) = src.strip_prefix("---") else {
        return (None, src);
    };
    let Some(nl) = rest.find('\n') else {
        return (None, src);
    };
    if !rest[..nl].trim().is_empty() {
        return (None, src);
    }
    let rest = &rest[nl + 1..];
    let mut off = 0;
    for line in rest.split_inclusive('\n') {
        if line.trim_end() == "---" {
            return (Some(&rest[..off]), &rest[off + line.len()..]);
        }
        off += line.len();
    }
    (None, src)
}

pub fn parse(src: &str) -> Result<Pairs, String> {
    let lines: Vec<&str> = src.lines().collect();
    let mut out: Pairs = Vec::new();
    // (indent, dotted key) of the maps we are currently inside.
    let mut stack: Vec<(usize, String)> = Vec::new();
    let mut i = 0;
    while i < lines.len() {
        let raw = lines[i];
        i += 1;
        let text = raw.trim_start();
        if text.is_empty() || text.starts_with('#') {
            continue;
        }
        let indent = raw.len() - text.len();
        if raw[..indent].contains('\t') {
            return Err(format!("line {i}: tabs are not allowed for indentation"));
        }
        if text == "-" || text.starts_with("- ") {
            // A list may sit at the same indent as its key.
            while stack.last().is_some_and(|(n, _)| *n > indent) {
                stack.pop();
            }
            let key = match stack.last() {
                Some((_, k)) => k.clone(),
                None => return Err(format!("line {i}: list item without a key")),
            };
            let item = scalar(strip_comment(text[1..].trim()));
            match out.iter_mut().find(|(k, _)| *k == key) {
                Some((_, v)) => {
                    v.push_str(", ");
                    v.push_str(&item);
                }
                None => out.push((key, item)),
            }
            continue;
        }
        while stack.last().is_some_and(|(n, _)| *n >= indent) {
            stack.pop();
        }
        let (key, value) =
            split_key(text).ok_or_else(|| format!("line {i}: expected `key: value`"))?;
        let path = match stack.last() {
            Some((_, p)) => format!("{p}.{key}"),
            None => key,
        };
        let value = strip_comment(value);
        if value.is_empty() {
            // Nothing nested below: an empty value, such as `jq:`.
            let next = lines[i..]
                .iter()
                .map(|l| (l.len() - l.trim_start().len(), l.trim_start()));
            let next = next
                .into_iter()
                .find(|(_, l)| !l.is_empty() && !l.starts_with('#'));
            let nested = next.is_some_and(|(n, l)| {
                n > indent || n == indent && (l == "-" || l.starts_with("- "))
            });
            if !nested {
                out.push((path.clone(), String::new()));
            }
            stack.push((indent, path));
        } else if is_block_marker(value) {
            let mut block: Vec<&str> = Vec::new();
            while i < lines.len() {
                let l = lines[i];
                if !l.trim().is_empty() && l.len() - l.trim_start().len() <= indent {
                    break;
                }
                block.push(l);
                i += 1;
            }
            out.push((path, block_scalar(&block, value.starts_with('>'))));
        } else {
            flow(path, value, &mut out);
        }
    }
    Ok(out)
}

/// A value on the same line as its key: an inline map (`{a: 1, b: 2}`) or a
/// scalar. Something in braces that is not a map, like `{script}`, is text.
fn flow(path: String, value: &str, out: &mut Pairs) {
    let inner = value.strip_prefix('{').and_then(|v| v.strip_suffix('}'));
    let pairs: Option<Vec<(String, &str)>> =
        inner.and_then(|inner| split_items(inner).into_iter().map(split_key).collect());
    match pairs {
        Some(pairs) if !pairs.is_empty() => {
            for (key, value) in pairs {
                flow(format!("{path}.{key}"), value, out);
            }
        }
        Some(_) => out.push((path, String::new())),
        None => out.push((path, scalar(value))),
    }
}

/// Splits the inside of `[...]` or `{...}` at its own commas, not those in
/// quotes or nested brackets.
fn split_items(inner: &str) -> Vec<&str> {
    let mut items = Vec::new();
    let mut quote: Option<char> = None;
    let mut depth = 0usize;
    let mut start = 0;
    for (at, c) in inner.char_indices() {
        match (quote, c) {
            (Some(q), _) if c == q => quote = None,
            (Some(_), _) => {}
            (None, '"') => quote = Some(c),
            // An apostrophe inside a word is not a quote.
            (None, '\'')
                if inner[start..at].trim_end().ends_with(':')
                    || inner[start..at].trim().is_empty() =>
            {
                quote = Some(c);
            }
            (None, '[' | '{') => depth += 1,
            (None, ']' | '}') => depth = depth.saturating_sub(1),
            (None, ',') if depth == 0 => {
                items.push(inner[start..at].trim());
                start = at + 1;
            }
            _ => {}
        }
    }
    items.push(inner[start..].trim());
    items.retain(|item| !item.is_empty());
    items
}

pub fn parse_bool(v: &str) -> Option<bool> {
    match v.to_ascii_lowercase().as_str() {
        "true" | "yes" | "on" | "1" => Some(true),
        "false" | "no" | "off" | "0" => Some(false),
        _ => None,
    }
}

fn split_key(text: &str) -> Option<(String, &str)> {
    let bytes = text.as_bytes();
    let start = match bytes[0] {
        q @ (b'"' | b'\'') => text[1..].find(q as char)? + 2,
        _ => 0,
    };
    let colon = (start..bytes.len())
        .find(|&j| bytes[j] == b':' && bytes.get(j + 1).is_none_or(|c| *c == b' '))?;
    let key = scalar(text[..colon].trim());
    (!key.is_empty()).then(|| (key, text[colon + 1..].trim()))
}

fn strip_comment(value: &str) -> &str {
    let value = value.trim();
    if let Some(q) = value.chars().next().filter(|c| *c == '"' || *c == '\'') {
        // Find the closing quote, skipping `\"` and `''` escapes.
        let mut chars = value.char_indices().skip(1).peekable();
        while let Some((at, c)) = chars.next() {
            if c == '\\' && q == '"' {
                chars.next();
            } else if c == q {
                if q == '\'' && chars.peek().is_some_and(|(_, n)| *n == q) {
                    chars.next();
                } else {
                    return &value[..=at];
                }
            }
        }
        return value;
    }
    match value.find(" #") {
        Some(at) => value[..at].trim_end(),
        None if value.starts_with('#') => "",
        None => value,
    }
}

fn is_block_marker(value: &str) -> bool {
    let mut chars = value.chars();
    matches!(chars.next(), Some('|' | '>'))
        && chars.all(|c| c == '+' || c == '-' || c.is_ascii_digit())
}

fn block_scalar(lines: &[&str], fold: bool) -> String {
    let dedent = lines
        .iter()
        .filter(|l| !l.trim().is_empty())
        .map(|l| l.len() - l.trim_start().len())
        .min()
        .unwrap_or(0);
    let mut out = String::new();
    for line in lines {
        let line = line.get(dedent..).unwrap_or("").trim_end();
        if fold {
            if line.is_empty() {
                out.push('\n');
            } else {
                if !out.is_empty() && !out.ends_with('\n') {
                    out.push(' ');
                }
                out.push_str(line);
            }
        } else {
            out.push_str(line);
            out.push('\n');
        }
    }
    out.trim_end().to_string()
}

fn scalar(v: &str) -> String {
    let v = v.trim();
    if v.len() >= 2 && v.starts_with('"') && v.ends_with('"') {
        let mut out = String::new();
        let mut chars = v[1..v.len() - 1].chars();
        while let Some(c) = chars.next() {
            if c != '\\' {
                out.push(c);
                continue;
            }
            match chars.next() {
                Some('n') => out.push('\n'),
                Some('t') => out.push('\t'),
                Some(other) => out.push(other),
                None => out.push('\\'),
            }
        }
        out
    } else if v.len() >= 2 && v.starts_with('\'') && v.ends_with('\'') {
        v[1..v.len() - 1].replace("''", "'")
    } else if v.len() >= 2 && v.starts_with('[') && v.ends_with(']') {
        let items: Vec<String> = split_items(&v[1..v.len() - 1])
            .into_iter()
            .map(scalar)
            .filter(|s| !s.is_empty())
            .collect();
        items.join(", ")
    } else {
        v.to_string()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn get<'a>(pairs: &'a Pairs, key: &str) -> &'a str {
        &pairs.iter().find(|(k, _)| k == key).unwrap().1
    }

    #[test]
    fn frontmatter_split() {
        let (front, body) = split_frontmatter("---\nname: x\n---\n# Title\n");
        assert_eq!(front, Some("name: x\n"));
        assert_eq!(body, "# Title\n");
        assert_eq!(split_frontmatter("# Title\n"), (None, "# Title\n"));
        assert_eq!(split_frontmatter("---\nopen\n").0, None);
    }

    #[test]
    fn nested_maps_lists_and_scalars() {
        let src = "\
name: demo # trailing
description: >
  Folded text
  over lines.
allowed-tools: [Bash, Read]
tools:
- a
- b
wask:
  dir: file
  runners:
    py: \"python3 -u\"
  env:
    GREETING: 'it''s # fine'
metadata:
  wask.section: Tasks
literal: |
  one
  two
";
        let p = parse(src).unwrap();
        assert_eq!(get(&p, "name"), "demo");
        assert_eq!(get(&p, "description"), "Folded text over lines.");
        assert_eq!(get(&p, "allowed-tools"), "Bash, Read");
        assert_eq!(get(&p, "tools"), "a, b");
        assert_eq!(get(&p, "wask.dir"), "file");
        assert_eq!(get(&p, "wask.runners.py"), "python3 -u");
        assert_eq!(get(&p, "wask.env.GREETING"), "it's # fine");
        assert_eq!(get(&p, "metadata.wask.section"), "Tasks");
        assert_eq!(get(&p, "literal"), "one\ntwo");
    }

    #[test]
    fn inline_maps_and_empty_values() {
        let src = "\
metadata: { wask.prefix: \"task:\", nested: {a: 'x, y', b: [1, \"2, 3\"]} }
runner: {script}
requires:
  jq:
  git: # any
  node: \">=20, <23\"
env:
last:
";
        let p = parse(src).unwrap();
        assert_eq!(get(&p, "metadata.wask.prefix"), "task:");
        assert_eq!(get(&p, "metadata.nested.a"), "x, y");
        assert_eq!(get(&p, "metadata.nested.b"), "1, 2, 3");
        assert_eq!(get(&p, "runner"), "{script}");
        assert_eq!(get(&p, "requires.jq"), "");
        assert_eq!(get(&p, "requires.git"), "");
        assert_eq!(get(&p, "requires.node"), ">=20, <23");
        assert_eq!((get(&p, "env"), get(&p, "last")), ("", ""));
        assert!(!p.iter().any(|(k, _)| k == "requires"));
    }

    #[test]
    fn rejects_garbage() {
        assert!(parse("just some words").is_err());
        assert!(parse("- orphan").is_err());
    }
}
