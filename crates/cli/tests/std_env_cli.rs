#![forbid(unsafe_code)]

//! `std.env` through the CLI binary (SPEC 10.5): the CLI enables the bundled
//! module, inherited environment variables are readable, and `set`/`remove`
//! mutate the child process environment. Mutations run in the child `lv`
//! process so the test runner's own environment is never modified.

mod common;

use common::{run_cli_with_env, stderr, stdout, TempProject};

#[test]
fn cli_std_env_get_has_set_remove_and_vars_roundtrip() {
    let project = TempProject::new("roundtrip");
    let entry = project.write(
        "main.lv",
        r#"import std.env
print(env.get("LEVITAS_ENV_SEED"))
print(env.get("LEVITAS_ENV_SEED", "fallback"))
print(env.get("LEVITAS_ENV_EMPTY") == "")
print(env.get("LEVITAS_ENV_EMPTY", "fallback") == "")
print(env.get("LEVITAS_ENV_MISSING"))
print(env.get("LEVITAS_ENV_MISSING", "fallback"))
print(env.get("LEVITAS_ENV_MISSING", "42"))
print(env.has("LEVITAS_ENV_SEED"))
print(env.has("LEVITAS_ENV_EMPTY"))
print(env.has("LEVITAS_ENV_MISSING"))
env.set("LEVITAS_ENV_DYNAMIC", "one")
print(env.get("LEVITAS_ENV_DYNAMIC"))
env.set("LEVITAS_ENV_DYNAMIC", "two")
print(env.get("LEVITAS_ENV_DYNAMIC"))
print(env.has("LEVITAS_ENV_DYNAMIC"))
print(env.remove("LEVITAS_ENV_DYNAMIC"))
print(env.remove("LEVITAS_ENV_DYNAMIC"))
print(env.has("LEVITAS_ENV_DYNAMIC"))
print(env.get("LEVITAS_ENV_DYNAMIC", "gone"))
env.set("LEVITAS_ENV_DYNAMIC", "")
print(env.get("LEVITAS_ENV_DYNAMIC") == "")
print(env.get("LEVITAS_ENV_DYNAMIC", "fallback") == "")
env.set("LEVITAS_ENV_UNICODE", "héllo 🌍")
print(env.get("LEVITAS_ENV_UNICODE"))
m: map<string, string> = env.vars()
print(type(m))
print(m["LEVITAS_ENV_SEED"])
print(m.has("LEVITAS_ENV_EMPTY"))
print(m.has("LEVITAS_ENV_DYNAMIC"))
m.set("LEVITAS_ENV_LOCAL_ONLY", "x")
print(env.has("LEVITAS_ENV_LOCAL_ONLY"))
m.clear()
print(env.has("LEVITAS_ENV_SEED"))
"#,
    );
    let out = run_cli_with_env(
        &["run", entry.to_str().expect("path")],
        &[
            ("LEVITAS_ENV_SEED", "seeded"),
            ("LEVITAS_ENV_EMPTY", ""),
        ],
        &[
            "LEVITAS_ENV_DYNAMIC",
            "LEVITAS_ENV_MISSING",
            "LEVITAS_ENV_UNICODE",
            "LEVITAS_ENV_LOCAL_ONLY",
        ],
    );
    assert!(out.status.success(), "stderr={}", stderr(&out));
    let stdout = stdout(&out);
    let expected = [
        "seeded",
        "seeded",
        "true",
        "true",
        "none",
        "fallback",
        "42",
        "true",
        "true",
        "false",
        "one",
        "two",
        "true",
        "true",
        "false",
        "false",
        "gone",
        "true",
        "true",
        "héllo 🌍",
        "map",
        "seeded",
        "true",
        "true",
        "false",
        "true",
    ];
    assert_eq!(stdout.lines().collect::<Vec<_>>(), expected);
}

#[test]
fn cli_std_env_validation_errors_are_catchable() {
    let project = TempProject::new("errors");
    let entry = project.write(
        "main.lv",
        r#"import std.env
function main() -> none {
    seen: list<string> = []
    try { env.get("") } catch e { seen.append(e.kind) }
    try { env.set("A=B", "v") } catch e { seen.append(e.kind) }
    try { env.set("LEVITAS_ENV_ERR", "a\0b") } catch e { seen.append(e.kind) }
    print(seen)
    print(env.has("LEVITAS_ENV_ERR"))
}
main()
"#,
    );
    let out = run_cli_with_env(&["run", entry.to_str().expect("path")], &[], &["LEVITAS_ENV_ERR"]);
    assert!(out.status.success(), "stderr={}", stderr(&out));
    let text = stdout(&out);
    assert_eq!(
        text.lines().collect::<Vec<_>>(),
        ["[\"value\", \"value\", \"value\"]", "false"]
    );

    // Statically typed argument mismatches are compile-gate rejections.
    for (name, source) in [
        (
            "set_type.lv",
            "import std.env\nfunction main() -> none { env.set(\"LEVITAS_ENV_ERR\", 1) }\n",
        ),
        (
            "has_type.lv",
            "import std.env\nfunction main() -> none { print(env.has(1)) }\n",
        ),
    ] {
        let file = project.write(name, source);
        let out = run_cli_with_env(&["run", file.to_str().expect("path")], &[], &["LEVITAS_ENV_ERR"]);
        assert_eq!(out.status.code(), Some(1), "{name}: {}", stderr(&out));
        assert_eq!(stdout(&out), "", "{name}: no body may run");
        assert!(stderr(&out).contains("error:"), "{name}: {}", stderr(&out));
    }
}



#[test]
fn cli_std_env_named_keyword_mutation_and_readback_roundtrip() {
    let project = TempProject::new("keyword_roundtrip");
    let entry = project.write(
        "main.lv",
        r#"import std.env
key: string = "LEVITAS_ENV_KW_ROUNDTRIP"
print(env.has(name=key))
print(env.get(name=key, default="absent"))
env.set(name=key, value="first")
print(env.get(name=key))
print(env.has(name=key))
env.set(name=key, value="second")
print(env.get(name=key, default="fallback"))
print(env.remove(name=key))
print(env.has(name=key))
print(env.get(name=key, default="gone"))
"#,
    );
    let out = run_cli_with_env(
        &["run", entry.to_str().expect("path")],
        &[],
        &["LEVITAS_ENV_KW_ROUNDTRIP"],
    );
    assert!(out.status.success(), "stderr={}", stderr(&out));
    assert_eq!(
        stdout(&out).lines().collect::<Vec<_>>(),
        [
            "false",
            "absent",
            "first",
            "true",
            "second",
            "true",
            "false",
            "gone",
        ]
    );
}
