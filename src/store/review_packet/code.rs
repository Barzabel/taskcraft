//! Only inspect Git objects in a machine-local binding. No filesystem paths,
//! commands, refs, search patterns or arguments come from shared task data.
use super::{Materials, Store, sensitive};
use std::io::Read;
use std::path::Path;
use std::process::{Command, Stdio};

fn git(root: &Path, args: &[&str], cap: u64) -> Option<Vec<u8>> {
    let mut child = Command::new("git")
        .current_dir(root)
        .env_remove("GIT_DIR")
        .env_remove("GIT_WORK_TREE")
        .env_remove("GIT_INDEX_FILE")
        .env("GIT_OPTIONAL_LOCKS", "0")
        .env("GIT_NO_LAZY_FETCH", "1")
        .env("GIT_ALLOW_PROTOCOL", "")
        .args([
            "--no-pager",
            "--no-replace-objects",
            "-c",
            "core.fsmonitor=false",
        ])
        .args(args)
        .stdin(Stdio::null())
        .stderr(Stdio::null())
        .stdout(Stdio::piped())
        .spawn()
        .ok()?;
    let mut bytes = Vec::new();
    let read = child.stdout.take()?.take(cap + 1).read_to_end(&mut bytes);
    if read.is_err() || bytes.len() as u64 > cap {
        let _ = child.kill();
        let _ = child.wait();
        return None;
    }
    child.wait().ok()?.success().then_some(bytes)
}

fn hash(value: &str) -> bool {
    matches!(value.len(), 40 | 64) && value.bytes().all(|c| c.is_ascii_hexdigit())
}

fn source(path: &str) -> bool {
    path.len() <= 160
        && path
            .bytes()
            .all(|c| c.is_ascii_alphanumeric() || b"-_./".contains(&c))
        && path
            .split('/')
            .all(|s| !s.is_empty() && !s.starts_with('.'))
        && !sensitive(path)
        && matches!(
            Path::new(path).extension().and_then(|ext| ext.to_str()),
            Some(
                "rs" | "go"
                    | "py"
                    | "js"
                    | "ts"
                    | "tsx"
                    | "jsx"
                    | "java"
                    | "kt"
                    | "swift"
                    | "c"
                    | "h"
                    | "cpp"
                    | "cs"
                    | "sql"
                    | "rb"
                    | "php"
            )
        )
}

// Match throughout each changed file: writes and filters may be well
// outside the diff hunk. Only emit line numbers, never code or captures.
fn locations(body: &str, previous: Option<&str>) -> String {
    let rules: [(&str, &[&str]); 4] = [
        (
            "запись",
            &[
                "write", "save", "insert", ".push(", "update", "append", "persist",
            ],
        ),
        (
            "чтение",
            &["read", "load", ".get(", "select", ".iter(", "fetch"],
        ),
        (
            "фильтр",
            &[
                "filter",
                "retain(",
                "where ",
                "exclude",
                "matches!",
                "continue;",
            ],
        ),
        ("тест", &["#[test]", "assert", "test_", "test(", "expect("]),
    ];
    // Use new nonempty lines as anchors. A nearby writer deserves a slot
    // even when several unrelated writers precede it in a large module.
    let old = previous.map(|text| text.lines().collect::<std::collections::HashSet<_>>());
    let mut anchors = Vec::new();
    let mut lines: [Vec<usize>; 4] = Default::default();
    for (i, line) in body.lines().enumerate() {
        if old
            .as_ref()
            .is_some_and(|old| !line.trim().is_empty() && !old.contains(line))
        {
            anchors.push(i + 1);
        }
        let line = line.to_ascii_lowercase();
        for ((_, patterns), hits) in rules.iter().zip(&mut lines) {
            if patterns.iter().any(|pattern| line.contains(pattern)) {
                hits.push(i + 1);
            }
        }
    }
    let mut result = String::new();
    for ((kind, _), mut hits) in rules.iter().zip(lines) {
        if !hits.is_empty() {
            if hits.len() > 4 && !anchors.is_empty() {
                hits.sort_by_cached_key(|line| {
                    let i = anchors.partition_point(|n| n < line);
                    anchors[i.saturating_sub(1)..(i + 1).min(anchors.len())]
                        .iter()
                        .map(|n| n.abs_diff(*line))
                        .min()
                });
            }
            hits.truncate(4);
            result.push_str(&format!(" {kind} {hits:?}"));
        }
    }
    result
}

fn blob_text(root: &Path, blob: &str) -> Option<String> {
    if !hash(blob) || blob.bytes().all(|b| b == b'0') {
        return None;
    }
    String::from_utf8(git(root, &["cat-file", "blob", blob], 512 * 1024)?)
        .ok()
        .filter(|text| !text.contains('\0'))
}

fn changed(root: &Path, revision: &str) -> Option<(Vec<String>, bool)> {
    // --show-prefix also detects a binding that has become a subdirectory
    // of a different checkout. Reject shallow histories: diff-tree --root
    // would otherwise attribute the entire tree to a truncated parent.
    let head = git(
        root,
        &[
            "rev-parse",
            "--show-prefix",
            "--is-shallow-repository",
            "--verify",
            "HEAD^{commit}",
        ],
        80,
    )?;
    let head = std::str::from_utf8(&head)
        .ok()?
        .trim_end()
        .strip_prefix("\nfalse\n")?;
    if !hash(head) || head != revision {
        return None;
    }
    let diff = git(
        root,
        &[
            "diff-tree",
            "--root",
            "--no-commit-id",
            "-r",
            "--raw",
            "-z",
            "--no-abbrev",
            "--no-renames",
            "--no-ext-diff",
            "--no-textconv",
            head,
            "--",
        ],
        128 * 1024,
    )?;
    let mut fields = diff.split(|&b| b == 0);
    let mut rows = Vec::new();
    let mut partial = false;
    while let Some(meta) = fields.next().filter(|s| !s.is_empty()) {
        let path = std::str::from_utf8(fields.next()?).unwrap_or_default();
        let mut parts = std::str::from_utf8(meta).ok()?.split_ascii_whitespace();
        let mode = parts.nth(1)?;
        let previous = parts.next()?;
        let blob = parts.next()?;
        if rows.len() >= 8 || !source(path) || !matches!(mode, "100644" | "100755") || !hash(blob) {
            partial = true;
            continue;
        }
        if let Some(text) = blob_text(root, blob) {
            let old = blob_text(root, previous);
            rows.push(format!("{path}{}", locations(&text, old.as_deref())));
        } else {
            partial = true;
            rows.push(path.to_owned());
        }
    }
    Some((rows, partial))
}

#[test]
fn maps_unchanged_writer_near_new_filter_before_unrelated_writes() {
    let old = "save(a)\nsave(b)\nsave(c)\nsave(d)\nsave(e)\n";
    let lines = locations(&format!("{old}rows.filter(active)"), Some(old));
    assert_eq!(lines, " запись [5, 4, 3, 2] фильтр [6]");
}

pub(super) fn collect(store: &Store, project: &str, rev: &str, materials: &mut Materials) {
    let found = store.binding(project).ok().flatten().and_then(|binding| {
        let result = changed(&binding.root, rev)?;
        store.check_binding(project, &binding).ok()?;
        Some(result)
    });
    match found {
        Some((rows, partial)) if !rows.is_empty() => {
            if partial {
                materials.warn("Часть изменений Git пропущена.");
                materials.truncated = true;
            }
            materials.rows.push(format!(
                "Код последнего коммита (возможные строки, эвристика)\n{}",
                rows.join("\n")
            ));
        }
        _ => materials.warn("Нет карты кода. Сверьте привязку, HEAD и изменения кандидата."),
    }
}
