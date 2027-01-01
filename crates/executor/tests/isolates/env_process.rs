use super::*;

/// Regression (issue #243): isolates run on separate OS threads sharing the
/// process environment. One isolate mutating the environment through
/// `std.env` while another isolate resolves executables and starts child
/// processes through `std.process` must serialize on the shared
/// process-wide environment lock, not race `setenv` against `getenv`.
#[test]
fn concurrent_env_mutation_and_process_access_share_environment_lock() {
    let _serial = serial_lock();
    let key = format!("LEVITAS_ISOLATE_ENV_RACE_{}", std::process::id());
    #[cfg(windows)]
    let (program, args) = ("cmd.exe", r#"["/C", "exit 0"]"#);
    #[cfg(not(windows))]
    let (program, args) = ("/bin/sh", r#"["-c", "exit 0"]"#);
    let script = format!(
        r#"
import std.env
import std.process
from std.isolate import spawn

function mutate(n: int) -> int {{
    i = 0
    while i < n {{
        env.set("{key}", "v" + string(i))
        env.set("{key}_B", "w" + string(i))
        if env.has("{key}") != true {{ throw "has failed" }}
        env.remove("{key}")
        if env.has("{key}") != false {{ throw "remove failed" }}
        env.remove("{key}_B")
        i = i + 1
    }}
    return i
}}

function probe(n: int) -> int {{
    i = 0
    while i < n {{
        w = process.which("levitas-env-race-no-such-program")
        if w != none {{ throw "which unexpected" }}
        r = process.run("{program}", {args})
        if not r.success {{ throw "run failed" }}
        p = process.spawn("{program}", {args}, {{"stdout": "null", "stderr": "null"}})
        st = p.wait()
        if not st.success {{ throw "spawn failed" }}
        i = i + 1
    }}
    return i
}}

async function main() {{
    a: task<int> = spawn(mutate, 60)
    b: task<int> = spawn(probe, 3)
    out = [await a, await b]
    env.remove("{key}")
    env.remove("{key}_B")
    out.append(env.has("{key}"))
    return out
}}
await main()
"#,
        key = key,
        program = program,
        args = args,
    );
    let mut interp = repl_interp();
    let v = eval_repr(&mut interp, &script);
    assert_eq!(v, "[60, 3, false]");
}
