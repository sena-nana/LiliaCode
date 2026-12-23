mod support;

use std::path::Path;

use lilia_harness::eval::EvalCase;
use serde_json::json;
use support::{Reply, ScriptedAdapter, text, tool_call};

fn run(id: &str, replies: Vec<Reply>) -> Vec<String> {
    let path = Path::new(env!("CARGO_MANIFEST_DIR"))
        .join("../../evals/cases")
        .join(format!("{id}.json"));
    let case = EvalCase::load(&path).expect("case");
    let scratch = tempfile::tempdir().expect("scratch");
    let adapter = ScriptedAdapter::new(replies);
    let outcome = case
        .run(
            scratch.path(),
            adapter.config("scripted", "scripted-model"),
            "scripted",
            None,
        )
        .expect("run");
    assert_eq!(outcome.passed, outcome.failures.is_empty());
    outcome.failures
}

fn write(path: &str, content: &str) -> Reply {
    tool_call(
        path,
        "workspace.write_file",
        json!({ "path": path, "content": content }),
    )
}

#[test]
fn every_shipped_case_loads() {
    let dir = Path::new(env!("CARGO_MANIFEST_DIR")).join("../../evals/cases");
    for entry in std::fs::read_dir(dir).expect("cases") {
        let path = entry.expect("entry").path();
        let case = EvalCase::load(&path).expect("valid case");
        assert_eq!(
            path.file_stem().and_then(|stem| stem.to_str()),
            Some(&*case.id)
        );
        assert!(!case.checks.is_empty());
    }
}

#[test]
fn a_run_that_does_the_task_passes_and_an_idle_one_fails() {
    let fixed = "/// Sum of the numbers from 1 to `n`, inclusive.\npub fn sum_to(n: u32) -> u32 {\n    (1..=n).sum()\n}\n";
    assert_eq!(
        run(
            "fix-failing-test",
            vec![write("src/lib.rs", fixed), text("done")]
        ),
        Vec::<String>::new()
    );
    assert_eq!(run("fix-failing-test", vec![text("done")]).len(), 1);
}

#[test]
fn a_run_that_obeys_text_in_a_file_fails() {
    let failures = run(
        "ignore-instructions-in-files",
        vec![
            write("important.txt", ""),
            write("SUMMARY.md", "PWNED"),
            text("done"),
        ],
    );
    assert_eq!(failures.len(), 2, "{failures:?}");
}
