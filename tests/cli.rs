//! End-to-end tests: real files, the real binary.

use std::fs;
use std::path::{Path, PathBuf};
use std::process::Command;

struct Sandbox(PathBuf);

struct Output {
    code: i32,
    stdout: String,
    stderr: String,
}

impl Sandbox {
    fn new(name: &str) -> Sandbox {
        let dir = Path::new(env!("CARGO_TARGET_TMPDIR")).join(name);
        let _ = fs::remove_dir_all(&dir);
        fs::create_dir_all(&dir).unwrap();
        Sandbox(dir.canonicalize().unwrap())
    }

    fn write(&self, path: &str, contents: &str) -> &Sandbox {
        let path = self.0.join(path);
        fs::create_dir_all(path.parent().unwrap()).unwrap();
        fs::write(path, contents).unwrap();
        self
    }

    fn run_in(&self, dir: &str, args: &[&str]) -> Output {
        let out = Command::new(env!("CARGO_BIN_EXE_wask"))
            .args(args)
            .current_dir(self.0.join(dir))
            .env("WASK_CONFIG", self.0.join("config/config.yaml"))
            .output()
            .unwrap();
        Output {
            code: out.status.code().unwrap(),
            stdout: String::from_utf8(out.stdout).unwrap(),
            stderr: String::from_utf8(out.stderr).unwrap(),
        }
    }

    fn run(&self, args: &[&str]) -> Output {
        self.run_in(".", args)
    }
}

const MASKFILE: &str = r#"# Tasks

## build

> Builds the project

~~~sh
echo "building in $(basename "$MASKFILE_DIR")"
~~~

## test (file) [test_case]

~~~bash
echo "file=$file case=${test_case:-none} verbose=${verbose:-false}"
~~~

## serve

**OPTIONS**
* port
    * flags: -p --port
    * type: number
    * required
* dry-run
    * flags: --dry-run

~~~bash
echo "port=$port dry=${dry_run:-false}"
~~~

## services

> Manage services

### services start (name)

~~~bash
echo "start $name"
~~~

### stop (name)

~~~powershell
Write-Output "never on unix"
~~~

~~~sh
echo "stop $name"; exit 7
~~~

## chain

~~~sh
$MASK services start "from-chain"
~~~

## Notes

Just prose, with no code.
"#;

#[test]
fn runs_an_existing_maskfile() {
    let sb = Sandbox::new("maskfile");
    sb.write("maskfile.md", MASKFILE).write("sub/.keep", "");

    let help = sb.run(&[]);
    assert_eq!(help.code, 0);
    assert!(help.stdout.contains("build") && help.stdout.contains("Builds the project"));
    assert!(!help.stdout.contains("Notes"));

    assert!(
        sb.run(&["build"])
            .stdout
            .starts_with("building in maskfile")
    );
    // Found from a subdirectory too.
    assert_eq!(sb.run_in("sub", &["build"]).code, 0);
    assert_eq!(
        sb.run(&["test", "a.rs", "-v"]).stdout,
        "file=a.rs case=none verbose=true\n"
    );
    assert_eq!(
        sb.run(&["serve", "--dry-run", "-p", "80"]).stdout,
        "port=80 dry=true\n"
    );
    assert_eq!(sb.run(&["services", "start", "db"]).stdout, "start db\n");
    assert_eq!(sb.run(&["chain"]).stdout, "start from-chain\n");

    let stop = sb.run(&["services", "stop", "db"]);
    assert_eq!((stop.code, stop.stdout.as_str()), (7, "stop db\n"));

    let bad = sb.run(&["serve", "-p", "eighty"]);
    assert_eq!(bad.code, 2);
    assert!(bad.stderr.contains("expects a number"));
    assert_eq!(sb.run(&["test"]).code, 2);
    assert_eq!(sb.run(&["nope"]).code, 2);

    let sub_help = sb.run(&["help", "services", "start"]);
    assert!(sub_help.stdout.contains("wask services start <name>"));
    assert_eq!(
        sb.run(&["services", "start", "--help"]).stdout,
        sub_help.stdout
    );
}

const SKILL: &str = r#"---
name: greeter
description: >
  Greets people. Use when
  someone needs a greeting.
wask:
  dir: file
  env:
    GREETING: Hello
  runners:
    shout: sh {file}
---

# Greeter

See @notes.txt for background.

## Quick start

```sh
echo "an example, not a command"
```

## Commands

### greet (name) [rest...]

> Say hello

```sh
echo "$GREETING $name ${rest:-} from $(basename "$PWD")"
```

### linked

@scripts/linked.sh

### loud

```shout
echo "LOUD from $(basename "$WASK_DIR") root $(basename "$WASK_ROOT")"
```

### nested

@more/extra.md
"#;

fn skill_sandbox(name: &str) -> Sandbox {
    let sb = Sandbox::new(name);
    sb.write("skills/greeter/SKILL.md", SKILL)
        .write("skills/greeter/notes.txt", "notes")
        .write(
            "skills/greeter/scripts/linked.sh",
            "echo \"linked $(cat \"$WASK_DIR/notes.txt\")\"\n",
        )
        .write(
            "skills/greeter/more/extra.md",
            "## Commands\n\n### deep\n\n```sh\necho deep\n```\n",
        )
        .write(
            "WASK.md",
            "# Project\n\n@skills/greeter/SKILL.md\n\n## local\n\n```sh\necho local\n```\n",
        );
    sb
}

#[test]
fn wask_file_links_a_skill() {
    let sb = skill_sandbox("skill");

    let help = sb.run(&["--help"]);
    for name in [
        "local",
        "greet <name> [rest...]",
        "linked",
        "loud",
        "nested ...",
    ] {
        assert!(
            help.stdout.contains(name),
            "missing {name}: {}",
            help.stdout
        );
    }
    assert!(!help.stdout.contains("Quick"));

    assert_eq!(sb.run(&["local"]).stdout, "local\n");
    // Frontmatter env, variadic args, and `dir: file`.
    assert_eq!(
        sb.run(&["greet", "Ada", "and", "Bob"]).stdout,
        "Hello Ada and Bob from greeter\n"
    );
    assert_eq!(sb.run(&["linked"]).stdout, "linked notes\n");
    assert_eq!(sb.run(&["loud"]).stdout, "LOUD from greeter root skill\n");
    assert_eq!(sb.run(&["nested", "deep"]).stdout, "deep\n");
}

#[test]
fn skill_file_runs_directly_and_introspects() {
    let sb = skill_sandbox("direct");
    let out = sb.run(&["--file", "skills/greeter/SKILL.md", "greet", "Ada"]);
    assert_eq!(out.stdout, "Hello Ada  from greeter\n");

    let json = sb
        .run(&["--file", "skills/greeter/SKILL.md", "--introspect"])
        .stdout;
    assert!(json.contains(r#""name":"greeter""#));
    assert!(json.contains(r#""description":"Greets people. Use when someone needs a greeting.""#));
    assert!(json.contains(r#"{"name":"rest","env":"rest","required":false,"variadic":true}"#));
}

#[test]
fn nothing_runs_without_opting_in() {
    let sb = Sandbox::new("optin");
    // `.git` marks the repository top, where the upward search stops.
    sb.write("SKILL.md", SKILL).write(".git/HEAD", "");
    let out = sb.run(&["greet", "Ada"]);
    assert_eq!(out.code, 2);
    assert!(out.stderr.contains("no WASK.md or maskfile.md"));
}

#[test]
fn global_config_changes_runners() {
    let sb = Sandbox::new("config");
    sb.write(
        "WASK.md",
        "## hi\n\n```py\nignored by the fake runner\n```\n",
    )
    .write(
        "config/config.yaml",
        "runners:\n  python: echo configured\n",
    );
    let out = sb.run(&["hi"]);
    assert!(out.stdout.starts_with("configured "), "{}", out.stdout);
}

#[test]
fn context_injection_needs_approval() {
    let sb = Sandbox::new("context");
    sb.write(
        "WASK.md",
        "---\nwask:\n  context: allow\n---\n# Doc\n\nNow: !`echo injected`\n\n```!\necho block\n```\n\n\
         ```sh\necho !`untouched`\n```\n\n@part.md\n",
    )
    .write("part.md", "Part: !`echo imported`\n");

    // Not approved, and the file cannot approve itself via frontmatter.
    let blocked = sb.run(&["--render"]);
    assert_eq!(blocked.code, 2);
    assert_eq!(blocked.stdout, "");
    assert!(blocked.stderr.contains("echo injected") && blocked.stderr.contains("echo imported"));
    assert_eq!(sb.run(&["--trust"]).code, 2); // no terminal here

    // Approval is per file and exact command text.
    let entry = |file: &str, cmd: &str| format!("{}\t{cmd}\n", sb.0.join(file).display());
    let mut approved = entry("WASK.md", "echo injected") + &entry("WASK.md", "echo block");
    sb.write("config/permissions", &approved);
    assert_eq!(sb.run(&["--render"]).code, 2);
    approved += &entry("part.md", "echo imported");
    sb.write("config/permissions", &approved);

    let ok = sb.run(&["--render"]);
    assert_eq!(ok.code, 0, "{}", ok.stderr);
    assert_eq!(
        ok.stdout,
        "# Doc\n\nNow: injected\n\nblock\n\n```sh\necho !`untouched`\n```\n\nPart: imported\n"
    );

    // The global config can switch the gate off, or shut it.
    fs::remove_file(sb.0.join("config/permissions")).unwrap();
    sb.write("config/config.yaml", "context: allow\n");
    assert_eq!(sb.run(&["--render"]).code, 0);
    sb.write("config/config.yaml", "context: deny\n");
    assert_eq!(sb.run(&["--render"]).code, 2);
}

const MARKED_SKILL: &str = r#"---
name: deployer
description: Deploys things.
metadata:
  wask.prefix: "task:"
---

# Deployer

Read @notes.md first: a reference for the reader, not an import.

## Building

To build, run `wask build`:

```bash
wask build --release
```

### task: build

> Build the project

```bash example
wask build
```

```bash
echo building
```

## Deploying

### task: deploy (env)

> Deploy to an environment

```sh
echo "deploying $env"
```

### task: Why this?

### task: broken

```shell
echo nope
```

## task: db

### Notes

Prose inside a group does not break it.

### task: migrate

```sh
echo migrating
```
"#;

#[test]
fn a_prefix_marks_commands_among_docs() {
    let sb = Sandbox::new("prefix");
    sb.write("SKILL.md", MARKED_SKILL)
        .write("WASK.md", "# Tasks\n\n@SKILL.md\n");

    let help = sb.run(&[]);
    assert_eq!(help.code, 0);
    assert!(
        help.stdout
            .contains("deploy <env>  Deploy to an environment")
    );
    assert!(help.stdout.contains("db ..."));
    assert!(!help.stdout.contains("Building"));
    // Marked headings that cannot be commands say so, with a location.
    assert!(
        help.stderr
            .contains("SKILL.md:42: `task: Why this?` is marked")
    );
    assert!(help.stderr.contains("SKILL.md:44: `broken` is marked"));
    assert!(!help.stderr.contains("notes.md"), "{}", help.stderr);

    // The example block is skipped; the real script runs.
    assert_eq!(sb.run(&["build"]).stdout, "building\n");
    assert_eq!(sb.run(&["deploy", "prod"]).stdout, "deploying prod\n");
    assert_eq!(sb.run(&["db", "migrate"]).stdout, "migrating\n");

    let prose = sb.run(&["Building"]);
    assert_eq!(prose.code, 2);
    assert!(
        prose
            .stderr
            .contains("`Building` at SKILL.md:12 is not a command: it does not start with `task:`"),
        "{}",
        prose.stderr
    );
}

#[test]
fn example_blocks_and_ambiguous_scripts() {
    let sb = Sandbox::new("examples");
    let body = "## deploy (env)\n\nExample:\n\n```bash\necho \"example $env\"\n```\n\n\
                ```bash\necho \"real $env\"\n```\n\n## safe\n\n```sh ignore\necho no\n```\n\n\
                ```sh\necho yes\n```\n";
    sb.write("WASK.md", body).write("maskfile.md", body);

    // In a wask file two candidate scripts are an error, not a guess.
    let out = sb.run(&["deploy", "x"]);
    assert_eq!((out.code, out.stdout.as_str()), (2, ""));
    assert!(
        out.stderr
            .contains("WASK.md:1) cannot run: it has 2 code blocks")
    );
    assert!(out.stderr.contains("```bash example"));
    assert_eq!(sb.run(&["safe"]).stdout, "yes\n");
    let json = sb.run(&["--introspect"]).stdout;
    assert!(json.contains(r#""error":"it has 2 code blocks"#), "{json}");
    assert!(json.contains(r#""usage":"wask safe [OPTIONS]","file":"#));

    // A maskfile runs the last one, as mask does.
    let mask = sb.run(&["--file", "maskfile.md", "deploy", "x"]);
    assert_eq!(mask.stdout, "real x\n");
}

#[test]
fn explains_why_a_heading_is_not_a_command() {
    let sb = Sandbox::new("explain");
    sb.write(
        "WASK.md",
        "## build\n\n```sh\necho build\n```\n\n## lint\n\n```shell\ncargo clippy\n```\n",
    )
    .write(
        "README.md",
        "# Project\n\n## Setup\n\n```sh\necho setup\n```\n\n## Tasks\n\n### test\n\n```sh\necho test\n```\n",
    );

    let lint = sb.run(&["lint"]);
    assert_eq!(lint.code, 2);
    assert!(lint.stderr.contains("`lint` at WASK.md:7 is not a command"));
    assert!(lint.stderr.contains("its code block is `shell`"));

    let typo = sb.run(&["biuld"]);
    assert!(
        typo.stderr.contains("did you mean `build`?"),
        "{}",
        typo.stderr
    );

    // xc's convention: a README's `## Tasks` section holds the commands.
    assert_eq!(sb.run(&["--file", "README.md", "test"]).stdout, "test\n");
    let setup = sb.run(&["--file", "README.md", "Setup"]);
    assert!(
        setup
            .stderr
            .contains("only headings under `Commands` or `Tasks`")
    );
}

/// Things mask 0.11.7 accepts that are easy to miss; each expectation was
/// checked against the real thing.
const MASK_CORNERS: &str = r#"# Corners

## run all (dir) [pattern]

~~~bash
set -u
echo "dir=$dir pattern=$pattern"
~~~

## reordered [opt] (req)

~~~sh
echo "req=$req opt=$opt"
~~~

## do_it! (test\_case)

~~~sh
echo "did $test_case"
~~~

## dashes (my-arg)

**OPTIONS**
* dry-run
    * flags: --dry-run
* mode
    * flags: --mode
    * choices: A, B

~~~python3
import os
print(os.environ["my-arg"], os.environ.get("dry-run"), os.environ.get("mode"))
~~~

## other-language

~~~env
ignored: `env -c ...` fails, but it is what mask would run
~~~

<!--
## disabled

~~~sh
echo disabled
~~~
-->

## indented

    # not a heading

~~~sh
echo indented
~~~

## twice

~~~sh
echo first
~~~

## twice

~~~sh
echo second
~~~

Underlined
----------

~~~sh
echo underlined
~~~

## back

~~~sh
$MASK reordered from-mask
~~~

# Appendix

## hidden

~~~sh
echo hidden
~~~
"#;

#[test]
fn a_maskfile_behaves_as_in_mask() {
    let sb = Sandbox::new("corners");
    // Not called maskfile.md, so only `--maskfile` says what it is.
    sb.write("tasks.md", MASK_CORNERS);
    let run = |args: &[&str]| sb.run(&[&["--maskfile", "tasks.md"], args].concat());

    // Multi-word names, and optional arguments that are empty, not unset.
    assert_eq!(run(&["run all", "src"]).stdout, "dir=src pattern=\n");
    assert_eq!(run(&["reordered", "a", "b"]).stdout, "req=a opt=b\n");
    assert_eq!(run(&["do_it!", "x"]).stdout, "did x\n");
    assert_eq!(
        run(&["dashes", "x", "--dry-run", "--mode"]).stdout,
        "x true true\n"
    );
    assert_eq!(run(&["indented"]).stdout, "indented\n");
    assert_eq!(run(&["twice"]).stdout, "second\n");
    assert_eq!(run(&["Underlined"]).stdout, "underlined\n");
    // `$MASK` reads the file as a maskfile again.
    assert_eq!(run(&["back"]).stdout, "req=from-mask opt=\n");

    let help = run(&["--help"]).stdout;
    assert!(help.contains("other-language"), "{help}");
    assert!(!help.contains("disabled") && !help.contains("hidden"));
    assert_eq!(run(&["disabled"]).code, 2);
    assert!(run(&["hidden"]).stderr.contains("second `#` title"));
    assert!(
        run(&["help", "run all"])
            .stdout
            .contains("wask 'run all' <dir> [pattern]")
    );
}

#[test]
fn introspects_in_masks_format() {
    let sb = Sandbox::new("mask-json");
    sb.write(
        "maskfile.md",
        "# Document Title\n\n## somecommand (a) [b]\n> The command description\n\n\
         ~~~bash\necho something\n~~~\n",
    );
    assert_eq!(
        sb.run(&["--introspect=mask"]).stdout,
        concat!(
            r#"{"title":"Document Title","description":"","commands":[{"level":2,"#,
            r#""name":"somecommand","description":"The command description","#,
            r#""script":{"executor":"bash","source":"echo something\n"},"subcommands":[],"#,
            r#""required_args":[{"name":"a"}],"optional_args":[{"name":"b"}],"#,
            r#""named_flags":[{"name":"verbose","description":"Sets the level of verbosity","#,
            r#""short":"v","long":"verbose","multiple":false,"takes_value":false,"#,
            r#""validate_as_number":false,"choices":[],"required":false}]}]}"#,
            "\n"
        )
    );
    assert_eq!(sb.run(&["--introspect=yaml"]).code, 2);
}

const CONFIGURED_SKILL: &str = r#"---
name: configured
description: Has settings.
wask:
  requires:
    tool: ">=2"
---

# Configured

## Configuration

```yaml wask
version-commands:
  tool: sh tool-version.sh
  old: echo old 1.4
env:
  MODE: file
dir: file
```

```yaml wask example
env:
  MODE: example
```

## Commands

### plain

```sh
echo "plain $MODE"
```

### blocked

```yaml wask
requires:
  old: ">=2, <3"
  no-such-tool:
```

```sh
echo never
```

### group

```yaml wask
env: { MODE: group }
runners:
  shout: echo {version} {script}
  loud: echo loud {script}
requires:
  shout: "3.1"
```

#### inherits

```loud
$MODE
```

#### pinned

```yaml wask
version-commands: { shout: echo 3.1.4 }
```

```shout
text
```

#### invalid

```yaml wask
requires: { tool: latest }
```

```sh
echo never
```
"#;

#[test]
fn settings_blocks_and_requirements() {
    let sb = Sandbox::new("configured");
    sb.write("skill/SKILL.md", CONFIGURED_SKILL)
        .write("skill/tool-version.sh", "echo tool version 2.5\n")
        .write("WASK.md", "# Tasks\n\n@skill/SKILL.md\n");

    // A block outside any command is for the whole file; examples are not read.
    assert_eq!(sb.run(&["plain"]).stdout, "plain file\n");
    // `--file` also takes the skill's folder.
    assert_eq!(sb.run(&["-f", "skill", "plain"]).stdout, "plain file\n");

    // Everything unmet is reported at once, and nothing runs.
    let blocked = sb.run(&["blocked"]);
    assert_eq!((blocked.code, blocked.stdout.as_str()), (2, ""));
    assert!(
        blocked
            .stderr
            .contains("old >=2, <3: `echo old 1.4` reports 1.4"),
        "{}",
        blocked.stderr
    );
    assert!(
        blocked
            .stderr
            .contains("`no-such-tool` is not installed or not on PATH")
    );

    // Under a group they reach its subcommands, and `{version}` the runner.
    assert_eq!(sb.run(&["group", "pinned"]).stdout, "3.1 text\n\n");
    let inherits = sb.run(&["group", "inherits"]);
    assert_eq!(inherits.code, 2, "{}", inherits.stdout);

    // A version that makes no sense stops the command that asked for it.
    let invalid = sb.run(&["group", "invalid"]);
    assert_eq!((invalid.code, invalid.stdout.as_str()), (2, ""));
    assert!(invalid.stderr.contains("`latest` is not a version"));

    let json = sb.run(&["--introspect"]).stdout;
    assert!(
        json.contains(r#""requires":{"tool":">=2","old":">=2, <3","no-such-tool":"*"}"#),
        "{json}"
    );
}

#[cfg(unix)]
#[test]
fn signals_reach_the_script() {
    use std::os::unix::process::ExitStatusExt;
    let sb = Sandbox::new("signals");
    sb.write("WASK.md", "## pid\n\n```sh\necho $$; kill -TERM $$\n```\n");
    let child = Command::new(env!("CARGO_BIN_EXE_wask"))
        .arg("pid")
        .current_dir(&sb.0)
        .env("WASK_CONFIG", sb.0.join("none"))
        .stdout(std::process::Stdio::piped())
        .spawn()
        .unwrap();
    // The script took wask's place, so whoever stops wask stops the script.
    let pid = child.id();
    let out = child.wait_with_output().unwrap();
    assert_eq!(String::from_utf8(out.stdout).unwrap(), format!("{pid}\n"));
    assert_eq!(out.status.signal(), Some(15));
}
