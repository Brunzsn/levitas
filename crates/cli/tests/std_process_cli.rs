#![forbid(unsafe_code)]

//! `std.process` through the CLI binary (SPEC 10.5): the CLI enables the
//! bundled module; direct-argv execution, shell opt-in, stdin capture,
//! environment/cwd options, binary stdout, timeouts, spawning with streaming
//! pipes, wait/kill/drop, and executable lookup all run against the real
//! `lv` executable as a cross-platform child process.

mod common;

use common::{
    lv_path, lv_string, run_cli, run_cli_with_env, stderr as error_text,
    stdout as output_text, TempProject,
};
use std::path::Path;
use std::process::Output;

fn assert_ok(out: &Output) -> String {
    assert!(
        out.status.success(),
        "lv exited with {:?}\nstdout={}\nstderr={}",
        out.status,
        output_text(out),
        error_text(out)
    );
    output_text(out)
}

#[test]
fn cli_direct_argv_and_no_shell() {
    let project = TempProject::new("argv");
    let lv = env!("CARGO_BIN_EXE_lv");
    let helper = project.write("echo_args.lv", "print(args())\n");
    let entry = project.write(
        "main.lv",
        &format!(
            r#"import std.process
function main() -> none {{
    r = process.run({lv}, ["run", {helper}, "a b", "$HOME", "a&b", "", "two words"])
    print(r.exit_code)
    print(r.success)
    print(r.stdout.decode().trim())
    print(r.stderr.decode() == "")
    r2 = process.run({lv}, {{"args": ["run", {helper}, "map-option"]}})
    print(r2.stdout.decode().trim())
}}
main()
"#,
            lv = lv_path(Path::new(lv)),
            helper = lv_path(&helper)
        ),
    );
    let out = run_cli(&["run", entry.to_str().expect("path")], None);
    let stdout = assert_ok(&out);
    let lines: Vec<&str> = stdout.lines().collect();
    assert_eq!(
        lines,
        [
            "0",
            "true",
            "[\"a b\", \"$HOME\", \"a&b\", \"\", \"two words\"]",
            "true",
            "[\"map-option\"]"
        ]
    );
}

#[test]
fn cli_run_capture_env_cwd_stdin_and_errors() {
    let project = TempProject::new("options");
    let lv = env!("CARGO_BIN_EXE_lv");
    let sub = project.dir.join("subdir");
    std::fs::create_dir_all(&sub).expect("subdir");
    let io_helper = project.write(
        "io_helper.lv",
        r#"import std.env
import std.fs
print("out-line")
fs.stderr("err-line")
print("cwd:" + fs.basename(fs.cwd()))
print("var:" + (env.get("LEVITAS_PROC_VAR", "missing")))
print("seed:" + (env.get("LEVITAS_PROC_SEED", "missing")))
print("has_path:" + string(env.has("PATH")))
exit(7)
"#,
    );
    let stdin_helper = project.write(
        "stdin_helper.lv",
        r#"n: int = integer(args()[0])
for i in range(n) {
  print("got:" + input())
}
"#,
    );
    let entry = project.write(
        "main.lv",
        &format!(
            r#"import std.process
function main() -> none {{
    lv = {lv}
    io = {io_helper}
    stdin_helper = {stdin_helper}
    sub = {sub}
    r = process.run(lv, ["run", io], {{"cwd": sub, "env": {{"LEVITAS_PROC_VAR": "overlay", "LEVITAS_PROC_SEED": "override"}}}})
    print(type(r), r.exit_code, r.signal, r.success, r.timed_out, type(r.stdout), type(r.stderr))
    print(r.stdout.decode().trim())
    print(r.stderr.decode().trim())
    r2 = process.run(lv, ["run", io], {{"cwd": sub, "clear_env": true, "env": {{"LEVITAS_PROC_VAR": "only"}}}})
    print(r2.exit_code)
    print(r2.stdout.decode().trim())
    r3 = process.run(lv, ["run", stdin_helper, "2"], {{"stdin": "alpha\nbeta\n"}})
    print(r3.stdout.decode().trim())
    r4 = process.run(lv, ["run", stdin_helper, "1"], {{"stdin": bytes("gamma\n")}})
    print(r4.stdout.decode().trim())
    r5 = process.run(lv, ["run", stdin_helper, "1"], {{"stdin": none}})
    print(r5.stdout.decode().trim())
    seen: list<string> = []
    try {{ process.run("levitas-no-such-executable-9a1") }} catch e {{ seen.append(e.kind) }}
    try {{ process.run(lv, ["run", io], {{"cwd": "definitely-missing-dir-xyz"}}) }} catch e {{ seen.append(e.kind) }}
    try {{ process.spawn("levitas-no-such-executable-9a1") }} catch e {{ seen.append(e.kind) }}
    print(seen)
}}
main()
"#,
            lv = lv_path(Path::new(lv)),
            io_helper = lv_path(&io_helper),
            stdin_helper = lv_path(&stdin_helper),
            sub = lv_path(&sub),
        ),
    );
    let out = run_cli_with_env(
        &["run", entry.to_str().expect("path")],
        &[("LEVITAS_PROC_SEED", "from-parent")],
        &[],
    );
    let stdout = assert_ok(&out);
    assert!(
        stdout.starts_with("ProcessResult 7 none false false bytes bytes\n"),
        "{stdout}"
    );
    assert!(
        stdout.contains("out-line\ncwd:subdir\nvar:overlay\nseed:override\nhas_path:true\nerr-line\n7\nout-line\ncwd:subdir\nvar:only\nseed:missing\nhas_path:false"),
        "{stdout}"
    );
    assert!(stdout.contains("got:alpha\ngot:beta"), "{stdout}");
    assert!(stdout.contains("got:gamma"), "{stdout}");
    assert!(stdout.contains("got:\n"), "{stdout}");
    assert!(stdout.trim_end().ends_with("[\"io\", \"io\", \"io\"]"), "{stdout}");
}

#[test]
fn cli_non_utf8_stdout_captured_as_bytes() {
    let project = TempProject::new("bytes");
    let raw = project.dir.join("raw.bin");
    std::fs::write(&raw, [0xff, 0x00, 0xfe, 0x41]).expect("write raw");
    #[cfg(windows)]
    let producer = format!(
        "process.run(\"cmd.exe\", [\"/C\", \"type\", {}])",
        lv_path(&raw)
    );
    #[cfg(not(windows))]
    let producer = format!(
        "process.run(\"/bin/cat\", [{}])",
        lv_path(&raw)
    );
    let entry = project.write(
        "main.lv",
        &format!(
            r#"import std.process
function main() -> none {{
    r = {producer}
    print(type(r.stdout), r.stdout == bytes([255, 0, 254, 65]), r.stderr == bytes(""), r.exit_code, r.success)
}}
main()
"#,
            producer = producer
        ),
    );
    let out = run_cli(&["run", entry.to_str().expect("path")], None);
    let stdout = assert_ok(&out);
    assert_eq!(stdout.trim(), "bytes true true 0 true");
}

#[test]
fn cli_shell_opt_in_and_check() {
    let project = TempProject::new("shell");
    #[cfg(windows)]
    let command = "echo hi& echo oops 1>&2& exit /b 5";
    #[cfg(not(windows))]
    let command = "printf hi; printf oops >&2; exit 5";
    let entry = project.write(
        "main.lv",
        &format!(
            r#"import std.process
function main() -> none {{
    r = process.shell({command})
    print(r.exit_code, r.success, r.timed_out, r.stdout.decode().trim(), r.stderr.decode().trim())
    seen: list<string> = []
    try {{ process.shell({command}, {{"check": true}}) }} catch e {{ seen.append(e.kind + "|" + string(string(e).contains("exited with status 5"))) }}
    print(seen)
}}
main()
"#,
            command = lv_string(command)
        ),
    );
    let out = run_cli(&["run", entry.to_str().expect("path")], None);
    let stdout = assert_ok(&out);
    let lines: Vec<&str> = stdout.lines().collect();
    assert_eq!(lines, ["5 false false hi oops", "[\"process|true\"]"]);
}

#[test]
fn cli_timeouts_kill_drop_and_spawn_wait_limits() {
    let project = TempProject::new("timeout");
    let lv = env!("CARGO_BIN_EXE_lv");
    let sleeper = project.write("sleep.lv", "from std.time import sleep\nawait sleep(10000)\n");
    let entry = project.write(
        "main.lv",
        &format!(
            r#"import std.process
function drop_spawn(lv: string, sleeper: string) -> none {{
    p2 = process.spawn(lv, ["run", sleeper])
}}
function main() -> none {{
    lv = {lv}
    sleeper = {sleeper}
    r = process.run(lv, ["run", sleeper], {{"timeout_ms": 80}})
    print(r.timed_out, r.success, r.exit_code, r.signal, r.stdout == bytes(""), r.stderr == bytes(""))
    seen: list<string> = []
    try {{ process.run(lv, ["run", sleeper], {{"timeout_ms": 80, "check": true}}) }} catch e {{ seen.append(e.kind + "|" + string(string(e).contains("timed out"))) }}
    print(seen)
    p = process.spawn(lv, ["run", sleeper])
    p.kill()
    st = p.wait()
    drop_spawn(lv, sleeper)
    print(st.success, st.timed_out, st.exit_code)
    p3 = process.spawn(lv, ["run", sleeper])
    st3 = p3.wait(80)
    print(st3.timed_out, st3.success, st3.exit_code)
    p4 = process.spawn(lv, ["run", sleeper])
    r4 = p4.wait_with_output(80)
    print(r4.timed_out, r4.success, r4.exit_code, r4.stdout == bytes(""), r4.stderr == bytes(""))
}}
main()
"#,
            lv = lv_path(Path::new(lv)),
            sleeper = lv_path(&sleeper)
        ),
    );
    let out = run_cli(&["run", entry.to_str().expect("path")], None);
    let stdout = assert_ok(&out);
    let lines: Vec<&str> = stdout.lines().collect();
    // On Unix a timed-out child is killed by SIGKILL (signal 9); Windows
    // reports no signal.
    let timeout_signal = if cfg!(windows) { "none" } else { "9" };
    assert_eq!(
        lines[0],
        format!("true false none {timeout_signal} true true")
    );
    assert_eq!(lines[1], "[\"process|true\"]");
    assert_eq!(
        lines[2],
        if cfg!(windows) {
            "false false 1"
        } else {
            "false false none"
        }
    );
    assert_eq!(lines[3], "true false none");
    assert_eq!(lines[4], "true false none true true");
}

#[test]
fn cli_spawn_streaming_lines_chunks_and_wait_with_output() {
    let project = TempProject::new("spawn");
    let lv = env!("CARGO_BIN_EXE_lv");
    let interactive = project.write(
        "interactive.lv",
        r#"import std.fs
a: string = input()
b: string = input()
print("first:" + a)
print("second:" + b)
fs.stderr("warn")
exit(3)
"#,
    );
    let lines_helper = project.write(
        "lines.lv",
        "print(\"l1\")\nprint(\"l2\")\nprint(\"l3\")\n",
    );
    let entry = project.write(
        "main.lv",
        &format!(
            r#"import std.process
function main() -> none {{
    lv = {lv}
    inter = {interactive}
    lines = {lines_helper}
    p = process.spawn(lv, ["run", inter])
    print(type(p), string(p).starts_with("<process "), p == p.copy(), p.pid > 0, type(p.stdin), type(p.stdout), type(p.stderr), p.stdin == p.stdin, p.stdout == p.stdout)
    sin1 = p.stdin
    if sin1 is process_input {{
        sin1.write_text("one\n")
        sin1.write_bytes(bytes("two\n"))
        sin1.flush()
        sin1.close()
        sin1.close()
    }}
    sout1 = p.stdout
    if sout1 is process_output {{
        out = sout1.read_text()
        sout1.close()
        print(out.trim())
    }}
    serr1 = p.stderr
    if serr1 is process_output {{
        err = serr1.read_text()
        print(err.trim())
    }}
    st = p.wait()
    print(st.exit_code, st.success, st.timed_out, st.signal, type(st))
    print(p.wait().exit_code, p.kill())
    seen: list<string> = []
    sin2 = p.stdin
    if sin2 is process_input {{
        try {{ sin2.write_text("x") }} catch e {{ seen.append(e.kind + "|" + string(string(e).contains("stdin"))) }}
    }}
    sout2 = p.stdout
    if sout2 is process_output {{
        try {{ sout2.read_text() }} catch e {{ seen.append(e.kind + "|" + string(string(e).contains("stdout"))) }}
    }}
    print(seen)
    p2 = process.spawn(lv, ["run", inter])
    sin3 = p2.stdin
    if sin3 is process_input {{
        sin3.write_text("x\n")
        sin3.write_bytes(bytes("y\n"))
    }}
    r = p2.wait_with_output()
    print(type(r), r.exit_code, r.success, r.timed_out)
    print(r.stdout.decode().trim())
    print(r.stderr.decode().trim())
    p3 = process.spawn(lv, ["run", lines])
    acc: list<string> = []
    sout3 = p3.stdout
    if sout3 is process_output {{
        for line in sout3.lines() {{
            acc.append(line)
        }}
    }}
    st3 = p3.wait()
    print(acc, st3.exit_code)
    p4 = process.spawn(lv, ["run", lines])
    parts: list<string> = []
    sout4 = p4.stdout
    if sout4 is process_output {{
        it = sout4.chunks(4)
        while true {{
            step = it.next()
            if step.done {{ break }}
            sv = step.value
            if sv is bytes {{
                parts.append(sv.decode())
            }}
        }}
    }}
    st4 = p4.wait()
    print(parts, st4.exit_code)
}}
main()
"#,
            lv = lv_path(Path::new(lv)),
            interactive = lv_path(&interactive),
            lines_helper = lv_path(&lines_helper)
        ),
    );
    let out = run_cli(&["run", entry.to_str().expect("path")], None);
    let stdout = assert_ok(&out);
    let lines: Vec<&str> = stdout.lines().collect();
    assert_eq!(
        lines[0],
        "host true true true host host host true true"
    );
    assert_eq!(lines[1], "first:one");
    assert_eq!(lines[2], "second:two");
    assert_eq!(lines[3], "warn");
    assert_eq!(lines[4], "3 false false none ProcessStatus");
    assert_eq!(lines[5], "3 none");
    assert_eq!(lines[6], "[\"host|true\", \"host|true\"]");
    assert_eq!(lines[7], "ProcessResult 3 false false");
    assert_eq!(lines[8], "first:x");
    assert_eq!(lines[9], "second:y");
    assert_eq!(lines[10], "warn");
    assert_eq!(lines[11], "[\"l1\", \"l2\", \"l3\"] 0");
    assert_eq!(lines[12], "[\"l1\\nl\", \"2\\nl3\", \"\\n\"] 0");
}

#[test]
fn cli_which_pid_and_validation_errors() {
    let project = TempProject::new("which");
    let lv = env!("CARGO_BIN_EXE_lv");
    let shell_name = if cfg!(windows) { "cmd" } else { "sh" };
    let entry = project.write(
        "main.lv",
        &format!(
            r#"import std.process
function main() -> none {{
    lv = {lv}
    print([process.which(lv) == lv, process.which({shell}) != none, process.which("levitas-no-such-executable-9a1") == none, process.pid() > 0])
    seen: list<string> = []
    try {{ process.run("x", [], {{"check": "yes"}}) }} catch e {{ seen.append(e.kind) }}
    try {{ process.spawn("x", [], {{"stdout": "weird"}}) }} catch e {{ seen.append(e.kind) }}
    try {{ process.run("x", [], {{"args": ["a"], "nope": 1}}) }} catch e {{ seen.append(e.kind) }}
    print(seen)
}}
main()
"#,
            lv = lv_path(Path::new(lv)),
            shell = lv_string(shell_name)
        ),
    );
    let out = run_cli(&["run", entry.to_str().expect("path")], None);
    let stdout = assert_ok(&out);
    let lines: Vec<&str> = stdout.lines().collect();
    assert_eq!(lines, ["[true, true, true, true]", "[\"type\", \"value\", \"value\"]"]);
}

#[test]
fn cli_run_captures_large_stdout_and_stderr_without_deadlock() {
    let project = TempProject::new("large");
    let lv = env!("CARGO_BIN_EXE_lv");
    let helper = project.write(
        "big.lv",
        r#"import std.fs
for i in range(3000) {
  print("0123456789abcdefghijklmnopqrstuvwxyzABCDEFGHIJKLMNOPQRSTUVWXYZ")
  fs.stderr("0123456789abcdefghijklmnopqrstuvwxyzABCDEFGHIJKLMNOPQRSTUVWXYZ")
}
"#,
    );
    let entry = project.write(
        "main.lv",
        &format!(
            r#"import std.process
function main() -> none {{
    r = process.run({lv}, ["run", {helper}])
    print(r.exit_code, r.success, length(r.stdout), length(r.stderr), r.stdout == r.stderr)
}}
main()
"#,
            lv = lv_path(Path::new(lv)),
            helper = lv_path(&helper)
        ),
    );
    let out = run_cli(&["run", entry.to_str().expect("path")], None);
    let stdout = assert_ok(&out);
    assert_eq!(stdout.trim(), "0 true 189000 189000 true");
}
