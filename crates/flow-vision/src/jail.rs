use flow_core::{FlowError, FlowResult};
use std::process::Stdio;
use std::time::Duration;
use tokio::process::Command;

/// Sandboxed subprocess runner with hard timeout and kill-on-drop safety.
pub struct ProcessJail {
    pub timeout: Duration,
}

impl Default for ProcessJail {
    fn default() -> Self {
        Self {
            timeout: Duration::from_secs(90),
        }
    }
}

impl ProcessJail {
    pub async fn run(&self, program: &str, args: &[String]) -> FlowResult<(String, String)> {
        let mut cmd = Command::new(program);
        cmd.args(args)
            .stdin(Stdio::null())
            .stdout(Stdio::piped())
            .stderr(Stdio::piped())
            .kill_on_drop(true);

        let child = cmd
            .spawn()
            .map_err(|e| FlowError::VisionError(format!("Failed spawning `{program}`: {e}")))?;

        let output = tokio::time::timeout(self.timeout, child.wait_with_output())
            .await
            .map_err(|_| {
                FlowError::VisionError(format!(
                    "`{program}` timed out after {}s",
                    self.timeout.as_secs()
                ))
            })?
            .map_err(|e| FlowError::VisionError(format!("`{program}` wait failed: {e}")))?;

        let stdout = String::from_utf8_lossy(&output.stdout).to_string();
        let stderr = String::from_utf8_lossy(&output.stderr).to_string();
        if !output.status.success() {
            return Err(FlowError::VisionError(format!(
                "`{program}` exited {}: {}",
                output.status,
                stderr.lines().rev().take(6).collect::<Vec<_>>().into_iter().rev().collect::<Vec<_>>().join(" | ")
            )));
        }
        Ok((stdout, stderr))
    }
}
