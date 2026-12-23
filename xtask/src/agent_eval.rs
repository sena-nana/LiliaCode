use crate::{Result, command, repo_root, run as run_command};

pub fn run(arguments: &[String]) -> Result {
    run_command(
        command("cargo")
            .current_dir(repo_root()?)
            .args([
                "run",
                "--locked",
                "-p",
                "lilia-harness",
                "--example",
                "agent_eval",
                "--",
            ])
            .args(arguments),
        "agent evaluation",
    )
}
