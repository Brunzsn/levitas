use std::fmt::Write as _;
use std::fs;
use std::path::PathBuf;

/// Directory where `allocations`/`steps` markdown and JSON reports are written.
pub fn report_dir() -> PathBuf {
    if let Some(path) = std::env::var_os("CRITERION_HOME") {
        return PathBuf::from(path);
    }
    if let Some(path) = std::env::var_os("CARGO_TARGET_DIR") {
        return PathBuf::from(path).join("criterion");
    }
    PathBuf::from(env!("CARGO_MANIFEST_DIR"))
        .join("..")
        .join("..")
        .join("target")
        .join("criterion")
}

/// Write `<stem>.md` and `<stem>.json` into [`report_dir`].
pub fn write_report_files(stem: &str, markdown: &str, json: &str) {
    let directory = report_dir();
    fs::create_dir_all(&directory).expect("create report directory");
    fs::write(directory.join(format!("{stem}.md")), markdown).expect("write markdown report");
    fs::write(directory.join(format!("{stem}.json")), json).expect("write json report");
}

/// Render a GitHub-flavored markdown table with the given header and alignment
/// cells (`---` or `---:`). Row cells are already formatted.
pub fn markdown_table(headers: &[&str], align: &[&str], rows: &[Vec<String>]) -> String {
    let mut out = String::new();
    out.push_str("| ");
    out.push_str(&headers.join(" | "));
    out.push_str(" |\n| ");
    out.push_str(&align.join(" | "));
    out.push_str(" |\n");
    for row in rows {
        out.push_str("| ");
        out.push_str(&row.join(" | "));
        out.push_str(" |\n");
    }
    out
}

/// Render a JSON array from already-serialized object rows.
pub fn json_array(rows: &[String]) -> String {
    let mut json = String::from("[\n");
    for (index, row) in rows.iter().enumerate() {
        let comma = if index + 1 < rows.len() { "," } else { "" };
        writeln!(json, "  {}{}", row, comma).expect("format json row");
    }
    json.push_str("]\n");
    json
}

pub fn json_escape(text: &str) -> String {
    text.replace('\\', "\\\\").replace('"', "\\\"")
}
