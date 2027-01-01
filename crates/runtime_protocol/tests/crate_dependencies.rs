use std::{
    collections::{BTreeMap, BTreeSet},
    path::Path,
    process::Command,
};

const TEST_ONLY_CRATE: &str = "acp_mock";

struct Allowed {
    all_libraries: bool,
    named: BTreeSet<String>,
}

struct DocumentedCrates {
    allowed: BTreeMap<String, Allowed>,
    libraries: BTreeSet<String>,
}

fn parse_crates_document(document: &str) -> DocumentedCrates {
    let mut section = "";
    let mut allowed = BTreeMap::new();
    let mut libraries = BTreeSet::new();
    for line in document.lines() {
        if let Some(heading) = line.strip_prefix("## ") {
            section = heading;
        }

        let cells: Vec<&str> = line.trim_matches('|').split('|').map(str::trim).collect();
        let [name, _job, dependencies] = cells[..] else {
            continue;
        };
        let Some(name) = name
            .strip_prefix('`')
            .and_then(|name| name.strip_suffix('`'))
        else {
            continue;
        };
        if section == "Libraries" {
            libraries.insert(name.to_owned());
        }

        let named = dependencies.split('`').skip(1).step_by(2);
        let dependencies = Allowed {
            all_libraries: dependencies.starts_with("All libraries"),
            named: named
                .map(|name| match name.split_once('_') {
                    Some((
                        "runtime" | "ui" | "workspaces" | "swarm" | "memory" | "artefacts"
                        | "chats" | "phone" | "gpui",
                        _,
                    )) => name.to_owned(),
                    _ => format!("runtime_{name}"),
                })
                .collect(),
        };
        allowed.insert(name.to_owned(), dependencies);
    }

    DocumentedCrates { allowed, libraries }
}

fn violations(documented: &DocumentedCrates, metadata: &serde_json::Value) -> Vec<String> {
    let packages = metadata["packages"]
        .as_array()
        .expect("cargo metadata lists this");
    let ours: BTreeSet<&str> = packages
        .iter()
        .map(|package| package["name"].as_str().expect("cargo names every package"))
        .collect();
    let mut violations = Vec::new();
    for package in packages {
        let name = package["name"].as_str().expect("cargo names every package");
        let Some(allowed) = documented.allowed.get(name) else {
            violations.push(format!("{name} is not in crates.md"));
            continue;
        };
        let is_allowed = |dependency: &str| {
            allowed.named.contains(dependency)
                || allowed.all_libraries && documented.libraries.contains(dependency)
        };
        for dependency in package["dependencies"]
            .as_array()
            .expect("cargo metadata lists this")
        {
            let dependency_name = dependency["name"]
                .as_str()
                .expect("cargo names every package");
            let test_only = dependency["kind"] == "dev"
                && (dependency_name == TEST_ONLY_CRATE || dependency_name == name);
            if ours.contains(dependency_name) && !is_allowed(dependency_name) && !test_only {
                violations.push(format!("{name} may not depend on {dependency_name}"));
            }

            if dependency_name == "iroh" && name != "runtime_mesh" {
                violations.push(format!("{name} may not depend on iroh"));
            }
        }
    }

    violations
}

#[test]
fn every_crate_depends_only_on_what_crates_md_allows() {
    let root = Path::new(env!("CARGO_MANIFEST_DIR")).join("../..");
    let document = std::fs::read_to_string(root.join("docs-agent/crates.md")).unwrap();
    let output = Command::new(env!("CARGO"))
        .args(["metadata", "--no-deps", "--offline", "--format-version=1"])
        .current_dir(&root)
        .output()
        .unwrap();
    assert!(
        output.status.success(),
        "{}",
        String::from_utf8_lossy(&output.stderr)
    );
    let metadata = serde_json::from_slice(&output.stdout).unwrap();

    let violations = violations(&parse_crates_document(&document), &metadata);

    assert!(violations.is_empty(), "{}", violations.join("\n"));
}

#[test]
fn a_forbidden_dependency_is_reported() {
    let documented = parse_crates_document(
        "## Programs\n\
         | `runtime_server` | Job | All libraries, `proxy` |\n\
         | `runtime_proxy` | Job | `protocol` |\n\
         | `runtime_sandbox` | Job | None of ours |\n\
         ## Libraries\n\
         | `runtime_log` | Job | `protocol` |\n\
         | `runtime_protocol` | Types | None of ours |\n",
    );
    let metadata = serde_json::json!({ "packages": [
        { "name": "runtime_server", "dependencies": [
            { "name": "runtime_log", "kind": null },
            { "name": "runtime_proxy", "kind": null },
            { "name": "runtime_sandbox", "kind": null },
        ] },
        { "name": "runtime_proxy", "dependencies": [] },
        { "name": "runtime_sandbox", "dependencies": [] },
        { "name": "runtime_log", "dependencies": [
            { "name": "runtime_protocol", "kind": null },
            { "name": "acp_mock", "kind": "dev" },
            { "name": "runtime_server", "kind": "dev" },
            { "name": "iroh", "kind": null },
        ] },
        { "name": "runtime_protocol", "dependencies": [{ "name": "acp_mock", "kind": null }] },
        { "name": "acp_mock", "dependencies": [] },
    ] });

    assert_eq!(
        violations(&documented, &metadata),
        [
            "runtime_server may not depend on runtime_sandbox",
            "runtime_log may not depend on runtime_server",
            "runtime_log may not depend on iroh",
            "runtime_protocol may not depend on acp_mock",
            "acp_mock is not in crates.md",
        ]
    );
}
