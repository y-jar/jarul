//! Observed shell runner for `on_output = message | view | widget | stream`.
//!
//! Unlike [`crate::launch::spawn_shell`] (the detached, observe-nothing path
//! behind `on_output = "none"`), these commands are owned by jarul while it is
//! open: stdout and stderr are captured on capped background threads, the exit
//! code (or the killing signal) is checked, `timeout_ms` kills the command when
//! it expires, and only one one-shot shell runs at a time. The command is
//! spawned into its own process group (`process_group(0)`) so the whole group
//! can be killed at once on timeout, cancel, or jarul exit.
//!
//! Threading: [`spawn_active`] starts three short-lived threads per one-shot
//! command. Two readers drain the stdout/stderr pipes (capped at [`CAP`] bytes,
//! but kept draining past the cap so a chatty command never blocks on a full
//! pipe), and one enforcer polls `try_wait` while watching the deadline.
//!
//! [`spawn_stream`] is the long-running variant for `on_output = "stream"`:
//! readers publish tail-capped stdout/stderr snapshots into shared state and
//! wake the overlay (throttled), while the enforcer watches exit/timeout.
//! Dropping [`Stream`] kills the process group.

use std::io::Read;
use std::os::unix::process::{CommandExt, ExitStatusExt};
use std::process::{Command, ExitStatus, Stdio};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use egui::Context;

/// Cap on captured stdout/stderr, in bytes. A chatty command cannot blow
/// memory; the reader keeps draining past this so the command never wedges on
/// a full pipe.
const CAP: usize = 4096;

/// How often the enforcer polls `try_wait`. Bounds the latency of noticing a
/// deadline or a killed child; small enough to feel instant, large enough to
/// idle at ~0% CPU.
const POLL: Duration = Duration::from_millis(25);

/// One shell action to run, as requested by a menu item.
#[derive(Clone)]
pub struct ShellRequest {
    /// The `sh -c` command line.
    pub command: String,
    /// The item label, handed to the command as `JARUL_SELECTION` and shown in
    /// the "running: …" hint.
    pub selection: String,
    /// The current query, handed to the command as `JARUL_QUERY`.
    pub query: String,
    /// Deadline for the run; `None` waits indefinitely.
    pub timeout_ms: Option<u64>,
    /// `true` for `on_output = "view"` (scrollable panel), `false` for
    /// `"message"` (message row).
    pub view: bool,
}

/// The result of a finished shell run.
#[derive(Clone, Debug)]
pub struct Outcome {
    pub stdout: String,
    pub stderr: String,
    /// Exit code when the command exited normally (`None` for a signal death
    /// or a timeout kill).
    pub exit_code: Option<i32>,
    /// Signal number when the command was killed by a signal.
    pub signal: Option<i32>,
    /// `true` when the enforcer killed the command for exceeding `timeout_ms`.
    pub timed_out: bool,
}

impl Outcome {
    /// Exit status 0 and not killed by a timeout.
    pub fn success(&self) -> bool {
        !self.timed_out && self.exit_code == Some(0)
    }
}

/// A handle to a running shell, held by [`crate::app::App`].
///
/// Dropping it while the command is still live kills its process group, so a
/// replaced (cancelled) shell or a jarul exit never leaves the command running.
/// The enforcer takes the kill token once the child is reaped, so the drop
/// becomes a no-op, which also avoids killing a recycled pid.
pub struct Active {
    /// `None` until the command finishes; the App drains (takes) it.
    pub outcome: Arc<Mutex<Option<Outcome>>>,
    /// Which panel the result belongs in (read by the App when draining).
    pub view: bool,
    /// The kill token: `Some(pid)` while the process group is still ours to
    /// kill. `Drop` and the enforcer each `take` it under the lock at their
    /// kill decision, so exactly one of them ever signals (whoever observes
    /// `Some(pid)` owns the single `killpg`); the other sees `None` and skips.
    /// Once the enforcer has taken it (on exit, timeout, or error) a later
    /// `Drop` is a no-op, so a finished run never signals a recycled pid.
    live: Arc<Mutex<Option<i32>>>,
}

impl Drop for Active {
    fn drop(&mut self) {
        // `take` is atomic under the lock: whoever observes `Some(pid)` owns
        // the single kill. The enforcer takes the same token at each of its
        // kill decisions, so for a finished or cancelled-and-reaped run the
        // slot is already `None` and this is a no-op; if drop and enforcer
        // race, exactly one of them gets `Some(pid)` and signals.
        if let Some(pid) = self.live.lock().unwrap_or_else(|e| e.into_inner()).take() {
            kill_group(pid);
        }
    }
}

/// Spawns `request` and its reader/enforcer threads. The `egui::Context` is
/// cloned into the enforcer so it can wake the overlay when the run finishes.
/// Errors only from the initial `spawn` (a bad command line surfaces later as
/// a non-zero exit, like any `sh -c` failure).
pub fn spawn_active(request: &ShellRequest, ctx: &Context) -> Result<Active, String> {
    spawn_capped(request, ctx, CAP)
}

/// Like [`spawn_active`], but keeps up to `cap` bytes of stdout. Used by the
/// search action for larger candidate lists (e.g. file paths); stderr stays
/// capped at [`CAP`].
pub fn spawn_capped(request: &ShellRequest, ctx: &Context, cap: usize) -> Result<Active, String> {
    let mut child = Command::new("sh")
        .arg("-c")
        .arg(&request.command)
        .env("JARUL_SELECTION", &request.selection)
        .env("JARUL_QUERY", &request.query)
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .process_group(0)
        .spawn()
        .map_err(|err| err.to_string())?;
    let pid = child.id() as i32;

    let stdout = child.stdout.take().expect("piped stdout");
    let stderr = child.stderr.take().expect("piped stderr");
    let out_reader = std::thread::spawn(move || read_capped(stdout, cap));
    let err_reader = std::thread::spawn(move || read_capped(stderr, CAP));

    let outcome = Arc::new(Mutex::new(None));
    let live = Arc::new(Mutex::new(Some(pid)));

    let enforcer_outcome = outcome.clone();
    let enforcer_live = live.clone();
    let enforcer_ctx = ctx.clone();
    let timeout = request.timeout_ms;
    std::thread::spawn(move || {
        let start = Instant::now();
        let mut timed_out = false;
        let status: Option<ExitStatus> = loop {
            // Check for exit FIRST. A command that finished on its own must
            // report its real status even if the deadline lands in the same
            // poll interval; only a still-running child past its deadline is
            // a timeout. (Testing the deadline first used to mislabel a
            // just-exited command as timed out and lose its real status.)
            // Each kill below takes the `live` token under the lock, so the
            // enforcer and a concurrent `Drop` are mutually exclusive: whoever
            // observes `Some(pid)` owns the single `killpg` and the other skips
            // it. That closes the window where both could signal, or where
            // `Drop` could signal a pid the enforcer had already released. (A
            // pid recycled between the leader being reaped and the `killpg`
            // below is theoretically possible but practically not: it would
            // take the kernel reusing this exact pid as a new group leader
            // within microseconds, and `killpg` on an empty group just returns
            // ESRCH.)
            match child.try_wait() {
                Ok(Some(status)) => {
                    // The leader is gone. Kill the group anyway: a background
                    // descendant that inherited the pipes (e.g. `sleep 30 &`)
                    // would otherwise keep the readers blocked past the exit.
                    if let Some(p) = enforcer_live
                        .lock()
                        .unwrap_or_else(|e| e.into_inner())
                        .take()
                    {
                        kill_group(p);
                    }
                    break Some(status);
                }
                Ok(None) => {
                    if let Some(limit) = timeout {
                        if start.elapsed().as_millis() >= u128::from(limit) {
                            if let Some(p) = enforcer_live
                                .lock()
                                .unwrap_or_else(|e| e.into_inner())
                                .take()
                            {
                                kill_group(p);
                            }
                            let _ = child.wait();
                            timed_out = true;
                            break None;
                        }
                    }
                    std::thread::sleep(POLL);
                }
                Err(_) => {
                    if let Some(p) = enforcer_live
                        .lock()
                        .unwrap_or_else(|e| e.into_inner())
                        .take()
                    {
                        kill_group(p);
                    }
                    let _ = child.wait();
                    break None;
                }
            }
        };

        let stdout = out_reader.join().unwrap_or_default();
        let stderr = err_reader.join().unwrap_or_default();
        let (exit_code, signal) = match &status {
            Some(status) => (status.code(), status.signal()),
            None => (None, None),
        };
        *enforcer_outcome.lock().expect("outcome mutex") = Some(Outcome {
            stdout: String::from_utf8_lossy(&stdout).into_owned(),
            stderr: String::from_utf8_lossy(&stderr).into_owned(),
            exit_code,
            signal,
            timed_out,
        });
        enforcer_ctx.request_repaint();
    });

    Ok(Active {
        outcome,
        view: request.view,
        live,
    })
}

/// Live snapshot of a streaming shell run.
#[derive(Clone, Debug)]
pub struct StreamSnapshot {
    pub stdout: String,
    pub stderr: String,
    pub finished: bool,
    pub exit_code: Option<i32>,
    pub signal: Option<i32>,
    pub timed_out: bool,
    /// Increments whenever the captured output or status changes.
    pub version: u64,
}

impl StreamSnapshot {
    pub fn success(&self) -> bool {
        !self.timed_out && self.exit_code == Some(0)
    }

    pub fn headline(&self) -> String {
        headline_parts(
            self.timed_out,
            &self.stdout,
            &self.stderr,
            self.exit_code,
            self.signal,
        )
    }

    pub fn view_text(&self) -> String {
        view_text_parts(&self.stdout, &self.stderr)
    }
}

struct StreamState {
    stdout: Vec<u8>,
    stderr: Vec<u8>,
    finished: bool,
    exit_code: Option<i32>,
    signal: Option<i32>,
    timed_out: bool,
    version: u64,
}

/// A handle to a running streaming shell (`on_output = "stream"`).
///
/// Output updates arrive in the shared state while the process runs; dropping
/// the handle kills the process group, which is how Esc/Enter cancels a stream.
pub struct Stream {
    state: Arc<Mutex<StreamState>>,
    live: Arc<Mutex<Option<i32>>>,
}

impl Stream {
    pub fn snapshot(&self) -> StreamSnapshot {
        let state = self.state.lock().unwrap_or_else(|e| e.into_inner());
        StreamSnapshot {
            stdout: String::from_utf8_lossy(&state.stdout).into_owned(),
            stderr: String::from_utf8_lossy(&state.stderr).into_owned(),
            finished: state.finished,
            exit_code: state.exit_code,
            signal: state.signal,
            timed_out: state.timed_out,
            version: state.version,
        }
    }
}

impl Drop for Stream {
    fn drop(&mut self) {
        if let Some(pid) = self.live.lock().unwrap_or_else(|e| e.into_inner()).take() {
            kill_group(pid);
        }
    }
}

const STREAM_REPAINT_INTERVAL: Duration = Duration::from_millis(50);

/// Spawns a long-running command and publishes its output incrementally.
pub fn spawn_stream(request: &ShellRequest, ctx: &Context) -> Result<Stream, String> {
    let mut child = Command::new("sh")
        .arg("-c")
        .arg(&request.command)
        .env("JARUL_SELECTION", &request.selection)
        .env("JARUL_QUERY", &request.query)
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .process_group(0)
        .spawn()
        .map_err(|err| err.to_string())?;
    let pid = child.id() as i32;

    let stdout = child.stdout.take().expect("piped stdout");
    let stderr = child.stderr.take().expect("piped stderr");
    let state = Arc::new(Mutex::new(StreamState {
        stdout: Vec::new(),
        stderr: Vec::new(),
        finished: false,
        exit_code: None,
        signal: None,
        timed_out: false,
        version: 0,
    }));
    let live = Arc::new(Mutex::new(Some(pid)));

    let stdout_reader = {
        let state = state.clone();
        let ctx = ctx.clone();
        std::thread::spawn(move || stream_reader(stdout, state, false, ctx))
    };
    let stderr_reader = {
        let state = state.clone();
        let ctx = ctx.clone();
        std::thread::spawn(move || stream_reader(stderr, state, true, ctx))
    };

    let enforcer_state = state.clone();
    let enforcer_live = live.clone();
    let enforcer_ctx = ctx.clone();
    let timeout = request.timeout_ms;
    std::thread::spawn(move || {
        let start = Instant::now();
        let mut timed_out = false;
        let status: Option<ExitStatus> = loop {
            match child.try_wait() {
                Ok(Some(status)) => {
                    if let Some(p) = enforcer_live
                        .lock()
                        .unwrap_or_else(|e| e.into_inner())
                        .take()
                    {
                        kill_group(p);
                    }
                    break Some(status);
                }
                Ok(None) => {
                    if let Some(limit) = timeout {
                        if start.elapsed().as_millis() >= u128::from(limit) {
                            if let Some(p) = enforcer_live
                                .lock()
                                .unwrap_or_else(|e| e.into_inner())
                                .take()
                            {
                                kill_group(p);
                            }
                            let _ = child.wait();
                            timed_out = true;
                            break None;
                        }
                    }
                    std::thread::sleep(POLL);
                }
                Err(_) => {
                    if let Some(p) = enforcer_live
                        .lock()
                        .unwrap_or_else(|e| e.into_inner())
                        .take()
                    {
                        kill_group(p);
                    }
                    let _ = child.wait();
                    break None;
                }
            }
        };
        let _ = stdout_reader.join();
        let _ = stderr_reader.join();
        let (exit_code, signal) = match &status {
            Some(status) => (status.code(), status.signal()),
            None => (None, None),
        };
        {
            let mut state = enforcer_state.lock().unwrap_or_else(|e| e.into_inner());
            state.finished = true;
            state.exit_code = exit_code;
            state.signal = signal;
            state.timed_out = timed_out;
            state.version = state.version.wrapping_add(1);
        }
        enforcer_ctx.request_repaint();
    });

    Ok(Stream { state, live })
}

fn stream_reader<R: Read>(
    mut reader: R,
    state: Arc<Mutex<StreamState>>,
    stderr: bool,
    ctx: Context,
) {
    let mut chunk = [0u8; 1024];
    let mut last_repaint: Option<Instant> = None;
    loop {
        match reader.read(&mut chunk) {
            Ok(0) => break,
            Ok(n) => {
                {
                    let mut state = state.lock().unwrap_or_else(|e| e.into_inner());
                    let target = if stderr {
                        &mut state.stderr
                    } else {
                        &mut state.stdout
                    };
                    append_tail(target, &chunk[..n], CAP);
                    state.version = state.version.wrapping_add(1);
                }
                let should_repaint =
                    last_repaint.is_none_or(|last| last.elapsed() >= STREAM_REPAINT_INTERVAL);
                if should_repaint {
                    ctx.request_repaint();
                    last_repaint = Some(Instant::now());
                }
            }
            Err(ref err) if err.kind() == std::io::ErrorKind::Interrupted => continue,
            Err(_) => break,
        }
    }
}

fn append_tail(buffer: &mut Vec<u8>, data: &[u8], cap: usize) {
    if data.len() >= cap {
        buffer.clear();
        buffer.extend_from_slice(&data[data.len() - cap..]);
        return;
    }
    let excess = buffer.len().saturating_add(data.len()).saturating_sub(cap);
    if excess > 0 {
        buffer.drain(..excess);
    }
    buffer.extend_from_slice(data);
}

/// Kills the process group led by `pid`.
pub fn kill_group(pid: i32) {
    // SAFETY: `killpg` is a plain libc call on a group id we captured from a
    // child we spawned with `process_group(0)`. Killing a group with no
    // members returns ESRCH, which is ignored; SIGKILL cannot be caught or
    // block, which is exactly what a timeout/cancel/exit needs.
    unsafe {
        libc::killpg(pid as libc::pid_t, libc::SIGKILL);
    }
}

/// Reads `reader` to EOF, keeping at most `cap` bytes. Bytes past the cap are
/// consumed and discarded so the writing command never blocks on a full pipe.
fn read_capped<R: Read>(mut reader: R, cap: usize) -> Vec<u8> {
    let mut out = Vec::new();
    let mut chunk = [0u8; 1024];
    loop {
        match reader.read(&mut chunk) {
            Ok(0) => break,
            Ok(n) => {
                if out.len() < cap {
                    let room = cap - out.len();
                    out.extend_from_slice(&chunk[..n.min(room)]);
                }
            }
            // A signal can interrupt the read mid-stream; retry rather than
            // silently dropping the rest of the command's output.
            Err(ref err) if err.kind() == std::io::ErrorKind::Interrupted => continue,
            Err(_) => break,
        }
    }
    out
}

/// The one-line message-row summary of an outcome.
pub fn headline(outcome: &Outcome) -> String {
    headline_parts(
        outcome.timed_out,
        &outcome.stdout,
        &outcome.stderr,
        outcome.exit_code,
        outcome.signal,
    )
}

fn headline_parts(
    timed_out: bool,
    stdout: &str,
    stderr: &str,
    exit_code: Option<i32>,
    signal: Option<i32>,
) -> String {
    if timed_out {
        return "command timed out".to_owned();
    }
    if exit_code == Some(0) {
        let line = first_line(stdout);
        if line.is_empty() {
            return "(no output)".to_owned();
        }
        return truncate(&line, 100);
    }
    let err = first_line(stderr);
    if !err.is_empty() {
        return truncate(&err, 100);
    }
    match exit_code {
        Some(code) => format!("command failed (exit {code})"),
        None => match signal {
            Some(sig) => format!("command failed (signal {sig})"),
            None => "command failed".to_owned(),
        },
    }
}

/// The scrollable view-panel body: full stdout, then a labelled stderr section
/// when there is any.
pub fn view_text(outcome: &Outcome) -> String {
    view_text_parts(&outcome.stdout, &outcome.stderr)
}

fn view_text_parts(stdout: &str, stderr: &str) -> String {
    let mut text = stdout.to_owned();
    if !stderr.trim().is_empty() {
        if !text.ends_with('\n') {
            text.push('\n');
        }
        text.push_str("\n--- stderr ---\n");
        text.push_str(stderr);
    }
    text
}

fn first_line(text: &str) -> String {
    text.lines().next().unwrap_or("").trim_end().to_owned()
}

fn truncate(text: &str, max: usize) -> String {
    if text.chars().count() <= max {
        return text.to_owned();
    }
    let head: String = text.chars().take(max).collect();
    format!("{head}…")
}

#[cfg(test)]
mod tests {
    use super::*;

    fn outcome(stdout: &str, stderr: &str, exit_code: Option<i32>) -> Outcome {
        Outcome {
            stdout: stdout.to_owned(),
            stderr: stderr.to_owned(),
            exit_code,
            signal: None,
            timed_out: false,
        }
    }

    #[test]
    fn headline_success_shows_first_stdout_line() {
        let o = outcome("hello\nworld\n", "", Some(0));
        assert_eq!(headline(&o), "hello");
    }

    #[test]
    fn headline_success_without_output() {
        let o = outcome("", "", Some(0));
        assert_eq!(headline(&o), "(no output)");
    }

    #[test]
    fn headline_truncates_a_long_first_line() {
        let long = "x".repeat(250);
        let o = outcome(&format!("{long}\nsecond"), "", Some(0));
        let h = headline(&o);
        assert_eq!(h.chars().count(), 101, "100 chars + ellipsis");
        assert!(h.ends_with('…'));
    }

    #[test]
    fn headline_failure_prefers_first_stderr_line() {
        let o = outcome("out\n", "oops\nmore\n", Some(1));
        assert_eq!(headline(&o), "oops");
    }

    #[test]
    fn headline_failure_falls_back_to_exit_code() {
        let o = outcome("", "", Some(2));
        assert_eq!(headline(&o), "command failed (exit 2)");
    }

    #[test]
    fn headline_signal_death_names_the_signal() {
        let o = Outcome {
            stdout: String::new(),
            stderr: String::new(),
            exit_code: None,
            signal: Some(9),
            timed_out: false,
        };
        assert_eq!(headline(&o), "command failed (signal 9)");
    }

    #[test]
    fn headline_timeout_wins_over_everything() {
        let o = Outcome {
            stdout: "partial".to_owned(),
            stderr: "warn".to_owned(),
            exit_code: None,
            signal: Some(9),
            timed_out: true,
        };
        assert_eq!(headline(&o), "command timed out");
        assert!(!o.success());
    }

    #[test]
    fn view_text_appends_labelled_stderr() {
        let o = outcome("the output\n", "the error\n", Some(1));
        let text = view_text(&o);
        assert!(text.contains("the output"));
        assert!(text.contains("--- stderr ---"));
        assert!(text.contains("the error"));
        assert!(text.find("--- stderr ---").unwrap() > text.find("the output").unwrap());
    }

    #[test]
    fn view_text_is_stdout_only_when_stderr_is_empty() {
        let o = outcome("only stdout\n", "   \n", Some(0));
        assert_eq!(view_text(&o), "only stdout\n");
    }

    #[test]
    fn read_capped_caps_at_the_limit() {
        let data = vec![b'a'; 10_000];
        let read = read_capped(std::io::Cursor::new(data), CAP);
        assert_eq!(read.len(), CAP);
    }

    #[test]
    fn read_capped_returns_less_than_the_cap_when_input_is_short() {
        let data = vec![b'b'; 100];
        let read = read_capped(std::io::Cursor::new(data), CAP);
        assert_eq!(read.len(), 100);
    }

    fn request(command: &str, timeout_ms: Option<u64>) -> ShellRequest {
        ShellRequest {
            command: command.to_owned(),
            selection: "sel".to_owned(),
            query: String::new(),
            timeout_ms,
            view: false,
        }
    }

    /// Waits until the spawned shell posts its outcome, then returns it.
    /// Panics if it does not finish within `deadline`.
    fn wait_outcome(active: &Active, deadline: Duration) -> Outcome {
        let start = Instant::now();
        loop {
            if let Some(outcome) = active.outcome.lock().unwrap().take() {
                return outcome;
            }
            assert!(
                start.elapsed() < deadline,
                "the shell did not finish within the deadline"
            );
            std::thread::sleep(Duration::from_millis(10));
        }
    }

    #[test]
    fn runner_captures_stdout_of_a_successful_command() {
        let ctx = Context::default();
        let active = spawn_active(&request("echo hello", Some(5000)), &ctx).unwrap();
        let outcome = wait_outcome(&active, Duration::from_secs(10));
        assert!(outcome.success());
        assert_eq!(outcome.stdout, "hello\n");
        assert_eq!(outcome.exit_code, Some(0));
    }

    #[test]
    fn capped_capture_limits_stdout_to_the_requested_cap() {
        let ctx = Context::default();
        let active = spawn_capped(
            &request("printf abcdefghijklmnopqrstuvwxyz", Some(5000)),
            &ctx,
            10,
        )
        .unwrap();
        let outcome = wait_outcome(&active, Duration::from_secs(10));
        assert_eq!(outcome.stdout, "abcdefghij");
    }

    #[test]
    fn runner_captures_stderr_and_exit_code_of_a_failure() {
        let ctx = Context::default();
        let active = spawn_active(&request("echo oops >&2; exit 2", Some(5000)), &ctx).unwrap();
        let outcome = wait_outcome(&active, Duration::from_secs(10));
        assert!(!outcome.success());
        assert_eq!(outcome.stderr, "oops\n");
        assert_eq!(outcome.exit_code, Some(2));
        assert_eq!(headline(&outcome), "oops");
    }

    #[test]
    fn runner_kills_a_command_that_exceeds_its_timeout() {
        let ctx = Context::default();
        let active = spawn_active(&request("sleep 30", Some(100)), &ctx).unwrap();
        let outcome = wait_outcome(&active, Duration::from_secs(10));
        assert!(outcome.timed_out);
        assert_eq!(headline(&outcome), "command timed out");
    }

    #[test]
    fn runner_keeps_the_real_status_when_a_command_exits_near_its_deadline() {
        // Regression: the deadline check used to run before `try_wait`, so a
        // command that exited on its own just before the deadline could be
        // mislabelled as timed out and lose its real exit status. This child
        // exits at ~180ms and the 200ms deadline lands in the same 25ms poll
        // interval, so the old ordering reported a timeout; with `try_wait`
        // checked first the real (successful) status wins.
        //
        // The ~20ms margin between the exit and the deadline is deliberately
        // tight (the deadline must share the exit's poll interval for the old
        // ordering to mislabel it). On a heavily loaded machine `sleep 0.18`
        // could overshoot the deadline, so retry a few times: a genuine
        // regression times out on every attempt, a transient overshoot passes
        // on a later one.
        for attempt in 0..3 {
            let ctx = Context::default();
            let active = spawn_active(&request("sleep 0.18", Some(200)), &ctx).unwrap();
            let outcome = wait_outcome(&active, Duration::from_secs(10));
            if !outcome.timed_out {
                assert!(outcome.success());
                assert_eq!(outcome.exit_code, Some(0));
                return;
            }
            if attempt == 2 {
                panic!("command exited near its deadline but was reported as timed out");
            }
        }
    }

    #[test]
    fn runner_does_not_hang_on_a_backgrounded_straggler() {
        // The leader exits at once but leaves `sleep 20 &` holding the pipe
        // open. The enforcer kills the group as soon as the leader is gone, so
        // the readers unblock and the outcome arrives well before the
        // straggler's own 20s. (If the group-kill regressed, this would block
        // on the straggler and blow the 5s deadline.)
        let ctx = Context::default();
        let active = spawn_active(&request("echo done; sleep 20 &", Some(5000)), &ctx).unwrap();
        let outcome = wait_outcome(&active, Duration::from_secs(5));
        assert!(outcome.success());
        assert_eq!(outcome.stdout, "done\n");
    }

    fn wait_stream(
        stream: &Stream,
        deadline: Duration,
        mut ready: impl FnMut(&StreamSnapshot) -> bool,
    ) -> StreamSnapshot {
        let start = Instant::now();
        loop {
            let snapshot = stream.snapshot();
            if ready(&snapshot) {
                return snapshot;
            }
            assert!(
                start.elapsed() < deadline,
                "stream did not reach the expected state within the deadline"
            );
            std::thread::sleep(Duration::from_millis(10));
        }
    }

    #[test]
    fn stream_publishes_output_before_exit_then_finishes() {
        let ctx = Context::default();
        let stream = spawn_stream(
            &request("printf one; sleep 0.3; printf two", Some(5000)),
            &ctx,
        )
        .unwrap();
        let partial = wait_stream(&stream, Duration::from_secs(5), |snapshot| {
            snapshot.stdout.contains("one")
        });
        assert!(
            !partial.finished,
            "partial output should arrive while running"
        );
        let final_snapshot = wait_stream(&stream, Duration::from_secs(5), |snapshot| {
            snapshot.finished
        });
        assert!(final_snapshot.success());
        assert!(final_snapshot.stdout.contains("one"));
        assert!(final_snapshot.stdout.contains("two"));
    }

    #[test]
    fn stream_timeout_finishes_with_timed_out_snapshot() {
        let ctx = Context::default();
        let stream = spawn_stream(&request("sleep 30", Some(100)), &ctx).unwrap();
        let snapshot = wait_stream(&stream, Duration::from_secs(5), |snapshot| {
            snapshot.finished
        });
        assert!(snapshot.timed_out);
        assert_eq!(snapshot.headline(), "command timed out");
    }

    #[test]
    fn dropping_a_live_stream_kills_its_process_group() {
        let ctx = Context::default();
        let path = std::env::temp_dir().join(format!("jarul-stream-pid-{}", std::process::id()));
        let _ = std::fs::remove_file(&path);
        let command = format!("echo $$ > {}; exec sleep 30", path.display());
        let stream = spawn_stream(&request(&command, None), &ctx).unwrap();
        let pid = {
            let start = Instant::now();
            loop {
                if let Ok(text) = std::fs::read_to_string(&path) {
                    if let Ok(pid) = text.trim().parse::<i32>() {
                        break pid;
                    }
                }
                assert!(
                    start.elapsed() < Duration::from_secs(5),
                    "pid file never appeared"
                );
                std::thread::sleep(Duration::from_millis(10));
            }
        };
        drop(stream);
        let deadline = Instant::now() + Duration::from_secs(5);
        loop {
            let alive = unsafe { libc::kill(pid, 0) } == 0;
            if !alive {
                break;
            }
            assert!(
                Instant::now() < deadline,
                "the cancelled stream process group should be dead"
            );
            std::thread::sleep(Duration::from_millis(10));
        }
        let _ = std::fs::remove_file(&path);
    }

    #[test]
    fn append_tail_keeps_the_latest_cap_bytes() {
        let mut buffer = Vec::new();
        for chunk in 0..20u8 {
            append_tail(&mut buffer, &[b'a' + chunk; 512], 4096);
        }
        assert_eq!(buffer.len(), 4096);
        assert_eq!(buffer[0], b'a' + 12);
        assert_eq!(buffer[buffer.len() - 1], b'a' + 19);
    }

    #[test]
    fn dropping_a_live_shell_kills_its_process_group() {
        // Cancel: dropping the handle while the command still runs must kill
        // the whole group, so the `sleep` does not outlive jarul.
        let ctx = Context::default();
        let active = spawn_active(&request("sleep 30", Some(5000)), &ctx).unwrap();
        let pid = active.live.lock().unwrap().unwrap();
        drop(active);

        // Poll until the (reaped) pid stops existing, or give up after 5s.
        let deadline = Instant::now() + Duration::from_secs(5);
        loop {
            // `kill(pid, 0)` probes for a live process without signalling it.
            let alive = unsafe { libc::kill(pid, 0) } == 0;
            if !alive || Instant::now() >= deadline {
                assert!(!alive, "the cancelled process group should be dead");
                break;
            }
            std::thread::sleep(Duration::from_millis(10));
        }
    }
}
