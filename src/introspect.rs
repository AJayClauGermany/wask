//! `--introspect`: the command tree as JSON, for tools and agents.

use crate::cli;
use crate::markdown::Doc;
use crate::model::{Command, Kind, Script, env_name};

fn string(s: &str) -> String {
    let mut out = String::from('"');
    for c in s.chars() {
        match c {
            '"' => out.push_str("\\\""),
            '\\' => out.push_str("\\\\"),
            '\n' => out.push_str("\\n"),
            '\r' => out.push_str("\\r"),
            '\t' => out.push_str("\\t"),
            c if (c as u32) < 0x20 => out.push_str(&format!("\\u{:04x}", c as u32)),
            c => out.push(c),
        }
    }
    out.push('"');
    out
}

fn optional(s: Option<&str>) -> String {
    s.map_or("null".to_string(), string)
}

fn array(items: impl Iterator<Item = String>) -> String {
    format!("[{}]", items.collect::<Vec<_>>().join(","))
}

/// `path` is the command's parents, then the command itself.
fn command(path: &mut Vec<&Command>) -> String {
    let cmd = *path.last().expect("path ends with the command");
    let args = array(cmd.args.iter().map(|a| {
        format!(
            "{{\"name\":{},\"env\":{},\"required\":{},\"variadic\":{}}}",
            string(&a.name),
            string(&env_name(&a.name)),
            a.required,
            a.variadic
        )
    }));
    let options = array(cmd.options.iter().map(|o| {
        let kind = match o.kind {
            Kind::Bool => "boolean",
            Kind::String => "string",
            Kind::Number => "number",
        };
        format!(
            "{{\"name\":{},\"env\":{},\"short\":{},\"long\":{},\"type\":\"{kind}\",\"choices\":{},\"required\":{},\"description\":{}}}",
            string(&o.name),
            string(&env_name(&o.name)),
            optional(o.short.map(String::from).as_deref()),
            optional(o.long.as_deref()),
            array(o.choices.iter().map(|c| string(c))),
            o.required,
            string(&o.desc)
        )
    }));
    let script = match &cmd.script {
        None => "null".to_string(),
        Some(Script::Inline { lang, source }) => {
            format!(
                "{{\"language\":{},\"source\":{}}}",
                string(lang),
                string(source)
            )
        }
        Some(Script::File(path)) => format!("{{\"file\":{}}}", string(&path.to_string_lossy())),
    };
    let requires: Vec<String> = cmd
        .settings
        .requires
        .iter()
        .map(|(tool, version)| format!("{}:{}", string(tool), string(version)))
        .collect();
    let requires = requires.join(",");
    let usage = cli::usage(path);
    let subs = array(cmd.subs.iter().map(|sub| {
        path.push(sub);
        let json = command(path);
        path.pop();
        json
    }));
    format!(
        "{{\"name\":{},\"description\":{},\"usage\":{},\"file\":{},\"line\":{},\"dir\":{},\"args\":{args},\"options\":{options},\"requires\":{{{requires}}},\"script\":{script},\"error\":{},\"subcommands\":{subs}}}",
        string(&cmd.name),
        string(&cmd.desc),
        string(&usage),
        string(&cmd.file.to_string_lossy()),
        cmd.line,
        string(&cmd.dir.to_string_lossy()),
        optional(cmd.conflict.as_deref()),
    )
}

pub fn document(doc: &Doc, file: &std::path::Path) -> String {
    format!(
        "{{\"file\":{},\"name\":{},\"title\":{},\"description\":{},\"commands\":{}}}",
        string(&file.to_string_lossy()),
        optional(doc.name.as_deref()),
        optional(doc.title.as_deref()),
        optional(doc.description.as_deref()),
        array(doc.commands.iter().map(|c| command(&mut vec![c])))
    )
}

/// One command in the shape of `mask --introspect`. `level` is that of its
/// heading, assuming no levels are skipped.
fn mask_command(cmd: &Command, level: usize) -> String {
    let args = |required: bool| {
        array(
            cmd.args
                .iter()
                .filter(|a| a.required == required)
                .map(|a| format!("{{\"name\":{}}}", string(&a.name))),
        )
    };
    let script = match &cmd.script {
        None => "null".to_string(),
        Some(Script::Inline { lang, source }) => format!(
            "{{\"executor\":{},\"source\":{}}}",
            string(lang),
            string(source)
        ),
        // mask has no linked scripts; the path is the closest thing.
        Some(Script::File(path)) => format!(
            "{{\"executor\":{},\"source\":{}}}",
            string(&path.extension().unwrap_or_default().to_string_lossy()),
            string(&path.to_string_lossy())
        ),
    };
    let options = match cmd.script {
        Some(_) => cli::effective_options(cmd),
        None => cmd.options.clone(),
    };
    let flags = array(options.iter().map(|o| {
        let desc = match o.desc.as_str() {
            cli::VERBOSE => "Sets the level of verbosity",
            desc => desc,
        };
        format!(
            "{{\"name\":{},\"description\":{},\"short\":{},\"long\":{},\"multiple\":false,\"takes_value\":{},\"validate_as_number\":{},\"choices\":{},\"required\":{}}}",
            string(&o.name),
            string(desc),
            string(&o.short.map(String::from).unwrap_or_default()),
            string(o.long.as_deref().unwrap_or_default()),
            o.kind != Kind::Bool,
            o.kind == Kind::Number,
            array(o.choices.iter().map(|c| string(c))),
            o.required
        )
    }));
    format!(
        "{{\"level\":{level},\"name\":{},\"description\":{},\"script\":{script},\"subcommands\":{},\"required_args\":{},\"optional_args\":{},\"named_flags\":{flags}}}",
        string(&cmd.name),
        string(&cmd.desc),
        array(cmd.subs.iter().map(|c| mask_command(c, level + 1))),
        args(true),
        args(false),
    )
}

/// `--introspect=mask`: the JSON `mask --introspect` prints, for tools built
/// on that.
pub fn mask_document(doc: &Doc) -> String {
    format!(
        "{{\"title\":{},\"description\":{},\"commands\":{}}}",
        string(doc.title.as_deref().unwrap_or_default()),
        string(doc.description.as_deref().unwrap_or_default()),
        array(doc.commands.iter().map(|c| mask_command(c, 2)))
    )
}

#[cfg(test)]
mod tests {
    #[test]
    fn escapes() {
        assert_eq!(super::string("a\"b\\\n\u{1}"), "\"a\\\"b\\\\\\n\\u0001\"");
    }
}
