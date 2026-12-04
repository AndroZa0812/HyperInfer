//! Verification gates — run shell commands to validate code changes.
//!
//! Gates are defined in `.hypercode/gates.toml` and executed after code changes
//! to ensure quality (tests, lint, type-check, etc.).

use crate::sandbox::SENSITIVE_ENV_VARS;
use serde::{Deserialize, Serialize};
use std::path::Path;
use std::time::Duration;
use tokio::time::timeout;

fn default_gate_timeout_secs() -> u64 {
    120
}

/// A single verification gate that runs a shell command.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct VerificationGate {
    pub name: String,
    pub command: String,
    #[serde(default = "default_gate_timeout_secs")]
    pub timeout_secs: u64,
    #[serde(default)]
    pub working_dir: Option<String>,
}

/// Top-level structure for `.hypercode/gates.toml`.
#[derive(Debug, Clone, Default, Serialize, Deserialize)]
pub struct GatesFile {
    #[serde(default)]
    pub gates: Vec<VerificationGate>,
}

/// Result of running a single verification gate.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct GateResult {
    pub name: String,
    pub command: String,
    pub passed: bool,
    pub exit_code: Option<i32>,
    pub stdout: String,
    pub stderr: String,
    pub duration_ms: u64,
    pub timed_out: bool,
}

/// Load verification gates from `<workspace_root>/.hypercode/gates.toml`.
/// Returns an empty vec if the file is missing or invalid.
pub fn load_gates_from_workspace(workspace_root: &Path) -> Vec<VerificationGate> {
    let gates_path = workspace_root.join(".hypercode").join("gates.toml");
    let content = match std::fs::read_to_string(&gates_path) {
        Ok(c) => c,
        Err(_) => return Vec::new(),
    };
    match toml::from_str::<GatesFile>(&content) {
        Ok(gf) => gf.gates,
        Err(_) => Vec::new(),
    }
}

/// Resolve and validate the working directory for a gate.
fn resolve_gate_cwd(
    workspace_root: &Path,
    gate: &VerificationGate,
) -> Result<std::path::PathBuf, String> {
    let canonical_root = workspace_root
        .canonicalize()
        .map_err(|e| format!("failed to canonicalize workspace root: {}", e))?;

    let cwd = match &gate.working_dir {
        Some(rel) => {
            let rel_path = Path::new(rel);
            if rel_path.is_absolute() {
                return Err(format!(
                    "working_dir '{}' must be relative to workspace root",
                    rel
                ));
            }
            if rel_path
                .components()
                .any(|c| matches!(c, std::path::Component::ParentDir))
            {
                return Err(format!(
                    "working_dir '{}' contains '..' which is not allowed",
                    rel
                ));
            }
            let joined = workspace_root.join(rel);
            let canonical_cwd = joined
                .canonicalize()
                .map_err(|e| format!("failed to canonicalize working_dir '{}': {}", rel, e))?;
            if !canonical_cwd.starts_with(&canonical_root) {
                return Err(format!(
                    "working_dir '{}' resolves outside workspace root",
                    rel
                ));
            }
            canonical_cwd
        }
        None => canonical_root,
    };

    Ok(cwd)
}

/// Truncate a string to at most `max_bytes` bytes, on a character boundary.
fn truncate_bytes(s: &str, max_bytes: usize) -> String {
    if s.len() <= max_bytes {
        return s.to_string();
    }
    let mut result = String::new();
    let mut byte_count = 0;
    for ch in s.chars() {
        let ch_bytes = ch.len_utf8();
        if byte_count + ch_bytes > max_bytes {
            break;
        }
        result.push(ch);
        byte_count += ch_bytes;
    }
    result
}

/// Run a single verification gate.
pub async fn run_gate(workspace_root: &Path, gate: &VerificationGate) -> GateResult {
    let start = std::time::Instant::now();

    let cwd = match resolve_gate_cwd(workspace_root, gate) {
        Ok(c) => c,
        Err(msg) => {
            let elapsed = start.elapsed().as_millis() as u64;
            return GateResult {
                name: gate.name.clone(),
                command: gate.command.clone(),
                passed: false,
                exit_code: None,
                stdout: String::new(),
                stderr: msg,
                duration_ms: elapsed,
                timed_out: false,
            };
        }
    };

    let mut cmd = tokio::process::Command::new("sh");
    cmd.arg("-c")
        .arg(&gate.command)
        .current_dir(&cwd)
        .kill_on_drop(true);
    for var in SENSITIVE_ENV_VARS {
        cmd.env_remove(var);
    }

    let timeout_duration = Duration::from_secs(gate.timeout_secs.max(1));
    let output = timeout(timeout_duration, cmd.output()).await;

    let elapsed = start.elapsed().as_millis() as u64;

    match output {
        Ok(Ok(output)) => {
            let stdout = truncate_bytes(&String::from_utf8_lossy(&output.stdout), 32_768);
            let stderr = truncate_bytes(&String::from_utf8_lossy(&output.stderr), 32_768);
            let passed = output.status.success();
            let exit_code = output.status.code();
            GateResult {
                name: gate.name.clone(),
                command: gate.command.clone(),
                passed,
                exit_code,
                stdout,
                stderr,
                duration_ms: elapsed,
                timed_out: false,
            }
        }
        Ok(Err(e)) => GateResult {
            name: gate.name.clone(),
            command: gate.command.clone(),
            passed: false,
            exit_code: None,
            stdout: String::new(),
            stderr: format!("failed to execute command: {}", e),
            duration_ms: elapsed,
            timed_out: false,
        },
        Err(_) => GateResult {
            name: gate.name.clone(),
            command: gate.command.clone(),
            passed: false,
            exit_code: None,
            stdout: String::new(),
            stderr: format!("gate timed out after {}s", gate.timeout_secs),
            duration_ms: elapsed,
            timed_out: true,
        },
    }
}

/// Run all verification gates sequentially.
pub async fn run_all_gates(workspace_root: &Path, gates: &[VerificationGate]) -> Vec<GateResult> {
    let mut results = Vec::with_capacity(gates.len());
    for gate in gates {
        let result = run_gate(workspace_root, gate).await;
        results.push(result);
    }
    results
}

/// Format a repair prompt for failing gates.
pub fn format_repair_prompt(results: &[GateResult]) -> String {
    let failing: Vec<&GateResult> = results.iter().filter(|r| !r.passed).collect();
    if failing.is_empty() {
        return String::new();
    }

    let mut prompt = String::from(
        "The following verification gates failed. Please diagnose and fix the issues:\n\n",
    );

    for (i, r) in failing.iter().enumerate() {
        prompt.push_str(&format!("### Gate {}: {}\n", i + 1, r.name));
        prompt.push_str(&format!("Command: `{}`\n", r.command));
        if let Some(code) = r.exit_code {
            prompt.push_str(&format!("Exit code: {}\n", code));
        }
        if r.timed_out {
            prompt.push_str("Status: timed out\n");
        }
        if !r.stdout.is_empty() {
            prompt.push_str(&format!("Stdout:\n```\n{}\n```\n", r.stdout));
        }
        if !r.stderr.is_empty() {
            prompt.push_str(&format!("Stderr:\n```\n{}\n```\n", r.stderr));
        }
        prompt.push('\n');
    }

    prompt.push_str(
        "Please analyze the failures above and make the necessary code changes to fix them.\n",
    );
    prompt
}

#[cfg(test)]
mod tests {
    use super::*;
    use tempfile::TempDir;

    #[tokio::test]
    async fn test_passing_gate() {
        let tmp = TempDir::new().unwrap();
        let gate = VerificationGate {
            name: "echo test".to_string(),
            command: "echo hello".to_string(),
            timeout_secs: 10,
            working_dir: None,
        };
        let result = run_gate(tmp.path(), &gate).await;
        assert!(result.passed);
        assert_eq!(result.exit_code, Some(0));
        assert!(result.stdout.contains("hello"));
    }

    #[tokio::test]
    async fn test_failing_gate() {
        let tmp = TempDir::new().unwrap();
        let gate = VerificationGate {
            name: "fail test".to_string(),
            command: "echo err >&2; exit 2".to_string(),
            timeout_secs: 10,
            working_dir: None,
        };
        let result = run_gate(tmp.path(), &gate).await;
        assert!(!result.passed);
        assert_eq!(result.exit_code, Some(2));
        assert!(result.stderr.contains("err"));
    }

    #[tokio::test]
    async fn test_timeout_gate() {
        let tmp = TempDir::new().unwrap();
        let gate = VerificationGate {
            name: "timeout test".to_string(),
            command: "sleep 5".to_string(),
            timeout_secs: 1,
            working_dir: None,
        };
        let result = run_gate(tmp.path(), &gate).await;
        assert!(!result.passed);
        assert!(result.timed_out);
    }

    #[tokio::test]
    async fn test_secret_env_stripping() {
        let tmp = TempDir::new().unwrap();
        std::env::set_var("OPENAI_API_KEY", "test-secret-key");
        let gate = VerificationGate {
            name: "env test".to_string(),
            command: "printenv OPENAI_API_KEY || true".to_string(),
            timeout_secs: 10,
            working_dir: None,
        };
        let result = run_gate(tmp.path(), &gate).await;
        assert!(result.passed);
        assert!(result.stdout.trim().is_empty());
        std::env::remove_var("OPENAI_API_KEY");
    }

    #[tokio::test]
    async fn test_path_traversal_rejection() {
        let tmp = TempDir::new().unwrap();
        let gate = VerificationGate {
            name: "traversal test".to_string(),
            command: "pwd".to_string(),
            timeout_secs: 10,
            working_dir: Some("../outside".to_string()),
        };
        let result = run_gate(tmp.path(), &gate).await;
        assert!(!result.passed);
        assert!(result.stderr.contains(".."));
    }

    #[test]
    fn test_load_gates_from_workspace() {
        let tmp = TempDir::new().unwrap();
        let hypercode_dir = tmp.path().join(".hypercode");
        std::fs::create_dir_all(&hypercode_dir).unwrap();
        let gates_file = hypercode_dir.join("gates.toml");
        std::fs::write(
            &gates_file,
            r#"
[[gates]]
name = "test"
command = "cargo test"
timeout_secs = 60

[[gates]]
name = "lint"
command = "cargo clippy"
"#,
        )
        .unwrap();

        let gates = load_gates_from_workspace(tmp.path());
        assert_eq!(gates.len(), 2);
        assert_eq!(gates[0].name, "test");
        assert_eq!(gates[0].command, "cargo test");
        assert_eq!(gates[0].timeout_secs, 60);
        assert_eq!(gates[1].name, "lint");
        assert_eq!(gates[1].timeout_secs, 120);
    }

    #[test]
    fn test_load_gates_missing_file() {
        let tmp = TempDir::new().unwrap();
        let gates = load_gates_from_workspace(tmp.path());
        assert!(gates.is_empty());
    }

    #[test]
    fn test_format_repair_prompt() {
        let results = vec![
            GateResult {
                name: "test".to_string(),
                command: "cargo test".to_string(),
                passed: true,
                exit_code: Some(0),
                stdout: "ok".to_string(),
                stderr: String::new(),
                duration_ms: 100,
                timed_out: false,
            },
            GateResult {
                name: "lint".to_string(),
                command: "cargo clippy".to_string(),
                passed: false,
                exit_code: Some(1),
                stdout: String::new(),
                stderr: "warning: unused variable".to_string(),
                duration_ms: 200,
                timed_out: false,
            },
        ];

        let prompt = format_repair_prompt(&results);
        assert!(prompt.contains("lint"));
        assert!(prompt.contains("cargo clippy"));
        assert!(prompt.contains("Exit code: 1"));
        assert!(prompt.contains("unused variable"));
        assert!(!prompt.contains("test"));
    }

    #[test]
    fn test_format_repair_prompt_empty() {
        let results = vec![GateResult {
            name: "test".to_string(),
            command: "cargo test".to_string(),
            passed: true,
            exit_code: Some(0),
            stdout: "ok".to_string(),
            stderr: String::new(),
            duration_ms: 100,
            timed_out: false,
        }];
        let prompt = format_repair_prompt(&results);
        assert!(prompt.is_empty());
    }
}
