//! The public Rust surface of a default-features build is exactly the one SPEC.md lists:
//! items from rustdoc's item list, members from the anchors on each item's page.

use std::collections::BTreeSet;
use std::path::Path;
use std::process::Command;

const SPEC: &str = include_str!("../SPEC.md");

fn spec_rows() -> Vec<(String, BTreeSet<String>)> {
    let ticks = |cell: &str| -> BTreeSet<String> {
        cell.split('`')
            .skip(1)
            .step_by(2)
            .map(String::from)
            .collect()
    };
    SPEC.lines()
        .filter_map(|l| {
            let c: Vec<&str> = l.split('|').map(str::trim).collect();
            let rust = c.len() > 5 && ["struct", "enum", "trait"].contains(&c[2]);
            rust.then(|| (ticks(c[1]).into_iter().next().unwrap(), ticks(c[3])))
        })
        .collect()
}

fn ids(html: &str) -> Vec<(String, String)> {
    let end = [
        "trait-implementations",
        "synthetic-implementations",
        "blanket-implementations",
    ]
    .iter()
    .filter_map(|s| html.find(&format!("id=\"{s}\"")))
    .min()
    .unwrap_or(html.len());
    html[..end]
        .split("id=\"")
        .skip(1)
        .filter_map(|r| r.split('"').next()?.split_once('.'))
        .map(|(k, n)| (k.into(), n.into()))
        .collect()
}

#[test]
fn the_public_rust_surface_is_the_one_the_spec_lists() {
    let tmp = Path::new(env!("CARGO_TARGET_TMPDIR")).join("surface");
    let cargo = std::env::var("CARGO").unwrap_or_else(|_| "cargo".into());
    let out = Command::new(cargo)
        .args(["doc", "--no-deps", "--offline", "--manifest-path"])
        .arg(Path::new(env!("CARGO_MANIFEST_DIR")).join("Cargo.toml"))
        .arg("--target-dir")
        .arg(&tmp)
        .output()
        .expect("spawn cargo doc");
    assert!(
        out.status.success(),
        "{}",
        String::from_utf8_lossy(&out.stderr)
    );
    let doc = tmp.join("doc/idle_detect");
    let all = std::fs::read_to_string(doc.join("all.html")).unwrap();
    let items: BTreeSet<(String, String)> = all
        .split("href=\"")
        .skip(1)
        .filter_map(|r| r.split('"').next()?.strip_suffix(".html")?.split_once('.'))
        .filter(|(k, n)| !k.contains('/') && !n.contains('/'))
        .map(|(k, n)| (k.into(), n.into()))
        .collect();
    let want = spec_rows();
    let want_items: BTreeSet<String> = want.iter().map(|(n, _)| n.clone()).collect();
    let got_items: BTreeSet<String> = items.iter().map(|(_, n)| n.clone()).collect();
    assert_eq!(got_items, want_items, "public items differ from SPEC.md");

    for (kind, name) in &items {
        let html = std::fs::read_to_string(doc.join(format!("{kind}.{name}.html"))).unwrap();
        let mut members = BTreeSet::new();
        let mut variants = 0;
        for (k, n) in ids(&html) {
            match k.as_str() {
                "method" | "tymethod" | "structfield" => members.insert(n),
                "variant" if name == "Reason" => {
                    variants += 1;
                    false
                }
                "variant" => members.insert(n),
                _ => false,
            };
        }
        let row = &want.iter().find(|(n, _)| n == name).unwrap().1;
        assert_eq!(&members, row, "{name}: public members differ from SPEC.md");
        if name == "Reason" {
            let table = SPEC
                .lines()
                .filter(|l| {
                    l.starts_with("| ")
                        && l.split('|')
                            .nth(1)
                            .is_some_and(|c| c.trim().parse::<u32>().is_ok())
                })
                .count();
            assert_eq!(
                variants, table,
                "Reason variants differ from the reason table"
            );
        }
    }
}

#[test]
fn an_engine_can_move_to_another_thread() {
    fn send<T: Send>() {}
    send::<idle_detect::Engine>();
}
