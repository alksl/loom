//! Evaluates `loom init <shell>` in the real shells, the way a dotfile's
//! `eval "$(loom init)"` does, isolated from the user's shell config.

use std::path::Path;
use std::process::{Command, Output};

const SHELLS: [&str; 3] = ["zsh", "bash", "fish"];

/// Prints `LOOM_SOCKET`, `LOOM_VAULT` and whether `loom` has completions, one per line, after
/// evaluating `loom init <shell>`.
fn script(shell: &str) -> &'static str {
    match shell {
        // compinit first, as a zshrc would; -D keeps it from writing a dump file.
        "zsh" => {
            r#"autoload -Uz compinit && compinit -u -D
eval "$("$LOOM_BIN" init zsh)"
printf '%s\n%s\n%s\n' "$LOOM_SOCKET" "$LOOM_VAULT" "${_comps[loom]}""#
        }
        "bash" => {
            r#"eval "$("$LOOM_BIN" init bash)"
printf '%s\n%s\n%s\n' "$LOOM_SOCKET" "$LOOM_VAULT" "$(complete -p loom >/dev/null && echo yes)""#
        }
        "fish" => {
            r#"eval "$($LOOM_BIN init fish)"
printf '%s\n%s\n%s\n' "$LOOM_SOCKET" "$LOOM_VAULT" (complete -c loom | count)"#
        }
        _ => unreachable!(),
    }
}

fn installed(shell: &str) -> bool {
    Command::new(shell)
        .arg("-c")
        .arg("true")
        .output()
        .is_ok_and(|out| out.status.success())
}

/// Runs the shell's script in `home` with `env`, or `None` (saying so) if the shell is missing.
fn eval(shell: &str, home: &Path, env: &[(&str, &str)]) -> Option<Vec<String>> {
    if !installed(shell) {
        eprintln!("skipping {shell}: not installed");
        return None;
    }
    let mut command = Command::new(shell);
    if shell == "fish" {
        command.arg("--no-config");
    }
    command
        .arg("-c")
        .arg(script(shell))
        .env_clear()
        .env("PATH", std::env::var_os("PATH").unwrap())
        .env("HOME", home)
        .env("ZDOTDIR", home)
        .env("LOOM_BIN", env!("CARGO_BIN_EXE_loom"));
    for (key, value) in env {
        command.env(key, value);
    }
    let out = command.output().unwrap();
    let stderr = String::from_utf8_lossy(&out.stderr);
    assert!(out.status.success(), "{shell}: {stderr}");
    assert!(stderr.is_empty(), "{shell} wrote to stderr: {stderr}");
    let stdout = String::from_utf8(out.stdout).unwrap();
    Some(stdout.lines().map(str::to_owned).collect())
}

#[test]
fn init_sets_the_defaults_and_completions_in_each_shell() {
    let home = tempfile::tempdir().unwrap();
    let run = home.path().join("run");
    let data = home.path().join("data");
    let env = [
        ("XDG_RUNTIME_DIR", run.to_str().unwrap()),
        ("XDG_DATA_HOME", data.to_str().unwrap()),
    ];

    for shell in SHELLS {
        let Some(lines) = eval(shell, home.path(), &env) else {
            continue;
        };
        assert_eq!(
            lines[0],
            run.join("loom/loomd.sock").to_str().unwrap(),
            "{shell}"
        );
        assert_eq!(lines[1], data.join("loom").to_str().unwrap(), "{shell}");
        assert!(
            ["_loom", "yes"].contains(&lines[2].as_str())
                || lines[2].parse::<u32>().unwrap_or(0) > 0,
            "{shell}: no completions for loom: {lines:?}"
        );
    }
}

#[test]
fn init_keeps_a_loom_socket_already_set() {
    let home = tempfile::tempdir().unwrap();
    let env = [
        ("XDG_RUNTIME_DIR", "/run/user/1000"),
        ("LOOM_SOCKET", "/srv/loom/custom.sock"),
        ("LOOM_VAULT", "/srv/loom/vault"),
    ];

    for shell in SHELLS {
        let Some(lines) = eval(shell, home.path(), &env) else {
            continue;
        };
        assert_eq!(lines[0], "/srv/loom/custom.sock", "{shell}");
        assert_eq!(lines[1], "/srv/loom/vault", "{shell}");
    }
}

#[test]
fn init_quotes_values_with_spaces_and_quotes() {
    let home = tempfile::tempdir().unwrap();
    let awkward = r#"/tmp/it's a "vault" $HOME `id` \n \ end"#;
    let env = [
        ("XDG_RUNTIME_DIR", "/run/user/1000"),
        ("XDG_DATA_HOME", awkward),
        ("LOOM_SOCKET", awkward),
    ];

    for shell in SHELLS {
        let Some(lines) = eval(shell, home.path(), &env) else {
            continue;
        };
        assert_eq!(lines[0], awkward, "{shell}");
        assert_eq!(lines[1], format!("{awkward}/loom"), "{shell}");
    }
}

fn init(args: &[&str], shell_env: &str) -> Output {
    Command::new(env!("CARGO_BIN_EXE_loom"))
        .arg("init")
        .args(args)
        .env("SHELL", shell_env)
        .env("XDG_RUNTIME_DIR", "/run/user/1000")
        .output()
        .unwrap()
}

#[test]
fn init_detects_the_shell_from_shell_and_rejects_an_unknown_one() {
    let detected = init(&[], "/usr/bin/zsh");
    assert!(detected.status.success());
    assert!(String::from_utf8_lossy(&detected.stdout).contains("compdef"));

    for out in [init(&["tcsh"], "/usr/bin/zsh"), init(&[], "/bin/tcsh")] {
        assert!(!out.status.success());
        assert!(out.stdout.is_empty());
        let stderr = String::from_utf8_lossy(&out.stderr);
        assert!(
            stderr.contains("tcsh") && stderr.contains("zsh, bash or fish"),
            "{stderr}"
        );
    }
}
