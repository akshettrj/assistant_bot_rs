//! The external programs that do the work (libvips, oxipng, exiftool), run
//! like the Claude CLI is: in their own empty directory, with nothing of the
//! bot's environment but `PATH`, within a time limit, and killed if the bot
//! stops waiting.
//!
//! [`Jobs`] limits how many files are processed at once, whatever the
//! programs each one runs.

use std::{
    ffi::OsStr,
    io::ErrorKind,
    path::Path,
    process::Stdio,
    sync::{Mutex, PoisonError},
    time::Duration,
};

use tokio::{process::Command, sync::Notify};

/// The most of a program's error output shown.
const MAX_ERROR: usize = 300;

/// An external program, as the settings name it.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Program {
    /// Its name, as in `modules.media.tools.<name>`.
    pub name: &'static str,
    /// What is run: a path, or a name found on the `PATH`.
    pub path: String,
}

impl Program {
    /// `name`, at `path` if one is set, else on the `PATH`.
    pub fn new(name: &'static str, path: Option<&str>) -> Self {
        Self {
            name,
            path: path.unwrap_or(name).to_string(),
        }
    }
}

#[derive(Debug, thiserror::Error)]
pub enum ToolError {
    #[error("`{path}` was not found: install it, or set modules.media.tools.{name}")]
    Missing { name: &'static str, path: String },
    #[error("`{0}` took longer than {1} s")]
    TimedOut(&'static str, u64),
    #[error("`{0}` failed: {1}")]
    Failed(&'static str, String),
    #[error("couldn't run `{0}`: {1}")]
    Io(&'static str, std::io::Error),
}

impl ToolError {
    pub fn is_missing(&self) -> bool {
        matches!(self, Self::Missing { .. })
    }
}

/// How programs are run: where and for how long.
#[derive(Clone, Copy, Debug)]
pub struct Sandbox<'a> {
    /// The job's working directory, empty but for what the job puts there.
    pub dir: &'a Path,
    pub timeout: Duration,
}

impl Sandbox<'_> {
    /// Runs `program` with `args`, and returns what it printed.
    pub async fn run<I, S>(&self, program: &Program, args: I) -> Result<String, ToolError>
    where
        I: IntoIterator<Item = S>,
        S: AsRef<OsStr>,
    {
        let mut command = Command::new(&program.path);
        command
            .args(args)
            .current_dir(self.dir)
            .env_clear()
            .env("HOME", self.dir)
            .stdin(Stdio::null())
            .stdout(Stdio::piped())
            .stderr(Stdio::piped())
            .kill_on_drop(true);
        if let Some(path) = std::env::var_os("PATH") {
            command.env("PATH", path);
        }
        tracing::trace!(program = program.name, ?command, "running");

        let child = command.spawn().map_err(|error| match error.kind() {
            ErrorKind::NotFound => ToolError::Missing {
                name: program.name,
                path: program.path.clone(),
            },
            _ => ToolError::Io(program.name, error),
        })?;
        let output = tokio::time::timeout(self.timeout, child.wait_with_output())
            .await
            .map_err(|_| ToolError::TimedOut(program.name, self.timeout.as_secs()))?
            .map_err(|error| ToolError::Io(program.name, error))?;
        if !output.status.success() {
            let stderr = String::from_utf8_lossy(&output.stderr);
            return Err(ToolError::Failed(program.name, shorten(&stderr)));
        }
        Ok(String::from_utf8_lossy(&output.stdout).into_owned())
    }
}

/// The end of a program's error output, where it says what went wrong.
fn shorten(stderr: &str) -> String {
    let stderr = stderr.trim();
    if stderr.is_empty() {
        return "no reason given".to_string();
    }
    match stderr.char_indices().rev().nth(MAX_ERROR) {
        Some((start, _)) => format!("…{}", &stderr[start..]),
        None => stderr.to_string(),
    }
}

/// How many jobs run at once. The limit is given on each start, so that
/// changing it in the settings applies to the next job.
#[derive(Debug, Default)]
pub struct Jobs {
    running: Mutex<usize>,
    finished: Notify,
}

/// A running job; dropping it lets the next one start.
#[derive(Debug)]
pub struct Job<'a> {
    jobs: &'a Jobs,
}

impl Jobs {
    /// Waits until fewer than `limit` jobs run, then starts one.
    pub async fn start(&self, limit: usize) -> Job<'_> {
        loop {
            let finished = self.finished.notified();
            tokio::pin!(finished);
            // Registered before checking, so that a job finishing in between
            // isn't missed.
            finished.as_mut().enable();
            {
                let mut running = self.running.lock().unwrap_or_else(PoisonError::into_inner);
                if *running < limit.max(1) {
                    *running += 1;
                    return Job { jobs: self };
                }
            }
            finished.await;
        }
    }

    /// How many jobs are running.
    pub fn running(&self) -> usize {
        *self.running.lock().unwrap_or_else(PoisonError::into_inner)
    }
}

impl Drop for Job<'_> {
    fn drop(&mut self) {
        *self
            .jobs
            .running
            .lock()
            .unwrap_or_else(PoisonError::into_inner) -= 1;
        self.jobs.finished.notify_waiters();
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[tokio::test]
    async fn jobs_wait_for_a_free_slot() {
        let jobs = Jobs::default();
        let first = jobs.start(1).await;
        let waiting = tokio::time::timeout(Duration::from_millis(50), jobs.start(1)).await;
        assert!(waiting.is_err(), "a second job waits");
        drop(waiting);

        let second = jobs.start(2).await;
        assert_eq!(jobs.running(), 2, "a higher limit lets it in");
        drop((first, second));

        let _next = jobs.start(1).await;
        assert_eq!(jobs.running(), 1);
    }

    #[tokio::test]
    async fn a_finished_job_wakes_a_waiting_one() {
        let jobs = std::sync::Arc::new(Jobs::default());
        let first = jobs.start(1).await;
        let waiter = {
            let jobs = std::sync::Arc::clone(&jobs);
            tokio::spawn(async move {
                let _job = jobs.start(1).await;
            })
        };
        tokio::task::yield_now().await;
        drop(first);
        tokio::time::timeout(Duration::from_secs(1), waiter)
            .await
            .expect("the waiting job starts")
            .unwrap();
    }

    #[tokio::test]
    async fn programs_run_sandboxed() {
        let dir = tempfile::tempdir().unwrap();
        let sandbox = Sandbox {
            dir: dir.path(),
            timeout: Duration::from_secs(5),
        };
        let sh = Program::new("sh", None);
        let output = sandbox
            .run(&sh, ["-c", "pwd; echo \"${ASSISTANT_SECRET:-none}\""])
            .await
            .unwrap();
        let dir = dir.path().canonicalize().unwrap();
        assert_eq!(output, format!("{}\nnone\n", dir.display()));

        let error = sandbox
            .run(&sh, ["-c", "echo broken >&2; exit 3"])
            .await
            .unwrap_err();
        assert_eq!(error.to_string(), "`sh` failed: broken");

        let missing = Program::new("vips", Some("/nonexistent/vips"));
        let error = sandbox.run(&missing, ["--version"]).await.unwrap_err();
        assert!(error.is_missing(), "{error}");
        assert_eq!(
            error.to_string(),
            "`/nonexistent/vips` was not found: install it, or set modules.media.tools.vips"
        );
    }

    #[tokio::test]
    async fn slow_programs_are_stopped() {
        let dir = tempfile::tempdir().unwrap();
        let sandbox = Sandbox {
            dir: dir.path(),
            timeout: Duration::from_millis(100),
        };
        let error = sandbox
            .run(&Program::new("sleep", None), ["5"])
            .await
            .unwrap_err();
        assert!(matches!(error, ToolError::TimedOut("sleep", 0)), "{error}");
    }

    #[test]
    fn long_errors_keep_their_end() {
        let long = format!("{}the reason", "x".repeat(500));
        let short = shorten(&long);
        assert!(short.starts_with('…') && short.ends_with("the reason"));
        assert_eq!(short.chars().count(), MAX_ERROR + 2);
    }
}
