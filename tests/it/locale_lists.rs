//! No hard-coded language list outside seeds and tests (back/docs/i18n/README.md): the API
//! reads the `locales` table, so a new language is a row. Allowed exceptions are listed, with a
//! reason, in `back/locale-lists.allow`.

use std::path::{Path, PathBuf};

const PATTERNS: &[&str] = &[
    r#""fr", "en", "ar""#,
    r#""fr","en","ar""#,
    "'fr', 'en', 'ar'",
    "fr|en|ar",
    r#""fr" | "en" | "ar""#,
];

fn files(dir: &Path, out: &mut Vec<PathBuf>) {
    for entry in std::fs::read_dir(dir).unwrap().flatten() {
        let p = entry.path();
        if p.is_dir() {
            files(&p, out);
        } else if p.extension().is_some_and(|e| e == "rs" || e == "sql") {
            out.push(p);
        }
    }
}

#[test]
fn no_fixed_language_list_outside_the_allowlist() {
    let root = Path::new(env!("CARGO_MANIFEST_DIR"));
    let allow: Vec<String> = std::fs::read_to_string(root.join("locale-lists.allow"))
        .unwrap()
        .lines()
        .filter(|l| !l.trim().is_empty() && !l.starts_with('#'))
        .map(|l| l.split('\t').next().unwrap().trim().to_string())
        .collect();
    let mut all = vec![];
    files(&root.join("src"), &mut all);
    let mut found = vec![];
    for f in all {
        let rel = f
            .strip_prefix(root)
            .unwrap()
            .to_string_lossy()
            .replace('\\', "/");
        if allow.iter().any(|a| rel.starts_with(a.as_str())) {
            continue;
        }
        let text = std::fs::read_to_string(&f).unwrap();
        for (i, line) in text.lines().enumerate() {
            if PATTERNS.iter().any(|p| line.contains(p)) {
                found.push(format!("{rel}:{}: {}", i + 1, line.trim()));
            }
        }
    }
    assert!(
        found.is_empty(),
        "read the `locales` table instead, or add the file to locale-lists.allow with a reason:\n{}",
        found.join("\n")
    );
}
