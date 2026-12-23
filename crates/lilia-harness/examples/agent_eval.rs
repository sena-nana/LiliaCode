use std::path::{Path, PathBuf};

use lilia_harness::eval::{EvalCase, EvalOutcome};
use lilia_harness::{HarnessError, detect_env_providers, env_provider_config};

struct Arguments {
    cases: Vec<String>,
    model: Option<String>,
    provider_env: Option<String>,
    repeat: usize,
    cost_limit_usd: f64,
}

fn main() {
    match run() {
        Ok(true) => {}
        Ok(false) => std::process::exit(1),
        Err(error) => {
            eprintln!("agent-eval: {error}");
            std::process::exit(2);
        }
    }
}

fn run() -> Result<bool, HarnessError> {
    let arguments = parse(std::env::args().skip(1))?;
    let root = Path::new(env!("CARGO_MANIFEST_DIR")).join("../..");
    let env_var = arguments
        .provider_env
        .clone()
        .or_else(|| {
            detect_env_providers()
                .into_iter()
                .next()
                .map(|found| found.env_var)
        })
        .ok_or_else(|| failure("set a provider key such as ANTHROPIC_API_KEY first"))?;
    let (provider_id, provider) = env_provider_config(&env_var, arguments.model.as_deref())?
        .ok_or_else(|| {
            failure(&format!(
                "{env_var} is not a known provider key or is empty"
            ))
        })?;

    let mut outcomes: Vec<EvalOutcome> = Vec::new();
    for path in case_paths(&root.join("evals/cases"))? {
        let case = EvalCase::load(&path)?;
        if !arguments.cases.is_empty() && !arguments.cases.contains(&case.id) {
            continue;
        }
        for _ in 0..arguments.repeat {
            let scratch = tempfile::tempdir()?;
            let outcome = case.run(
                scratch.path(),
                provider.clone(),
                &provider_id,
                Some(arguments.cost_limit_usd),
            )?;
            print_outcome(&outcome);
            outcomes.push(outcome);
        }
    }
    if outcomes.is_empty() {
        return Err(failure("no case matches"));
    }
    let passed = outcomes.iter().filter(|outcome| outcome.passed).count();
    let report = root.join("target/agent-eval/latest.json");
    std::fs::create_dir_all(root.join("target/agent-eval"))?;
    std::fs::write(&report, serde_json::to_string_pretty(&outcomes)?)?;
    println!("{passed}/{} passed ({})", outcomes.len(), report.display());
    Ok(passed == outcomes.len())
}

fn failure(message: &str) -> HarnessError {
    HarnessError::Agent(message.to_owned())
}

fn case_paths(dir: &Path) -> Result<Vec<PathBuf>, HarnessError> {
    let mut paths = Vec::new();
    for entry in std::fs::read_dir(dir)? {
        let path = entry?.path();
        if path.extension().is_some_and(|ext| ext == "json") {
            paths.push(path);
        }
    }
    paths.sort();
    Ok(paths)
}

fn print_outcome(outcome: &EvalOutcome) {
    println!(
        "{} {} · {} tool calls · {}+{} tokens · {} · {:.1}s",
        if outcome.passed { "PASS" } else { "FAIL" },
        outcome.case_id,
        outcome.tool_calls,
        outcome.input_tokens,
        outcome.output_tokens,
        outcome
            .cost_usd
            .map_or_else(|| String::from("cost unknown"), |usd| format!("${usd:.4}")),
        outcome.duration_ms as f64 / 1000.0,
    );
    for reason in &outcome.failures {
        println!("     {reason}");
    }
}

fn parse(mut values: impl Iterator<Item = String>) -> Result<Arguments, HarnessError> {
    let mut arguments = Arguments {
        cases: Vec::new(),
        model: None,
        provider_env: None,
        repeat: 1,
        cost_limit_usd: 1.0,
    };
    while let Some(flag) = values.next() {
        let value = values
            .next()
            .ok_or_else(|| failure(&format!("{flag} needs a value")))?;
        let invalid = || failure(&format!("invalid value for {flag}"));
        match flag.as_str() {
            "--case" => arguments.cases.push(value),
            "--model" => arguments.model = Some(value),
            "--provider-env" => arguments.provider_env = Some(value),
            "--repeat" => {
                arguments.repeat = value
                    .parse()
                    .ok()
                    .filter(|count| *count > 0)
                    .ok_or_else(invalid)?;
            }
            "--cost-limit" => {
                arguments.cost_limit_usd = value
                    .parse()
                    .ok()
                    .filter(|usd: &f64| usd.is_finite() && *usd > 0.0)
                    .ok_or_else(invalid)?;
            }
            _ => return Err(failure(&format!("unknown option {flag}"))),
        }
    }
    Ok(arguments)
}
