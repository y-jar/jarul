//! Live menu widgets: one-line text values supplied by shell commands.
//!
//! Widgets are opt-in (`widget = "text"` + `action.on_output = "widget"`).
//! Only widgets whose tiles are visible in the current menu view run; at most
//! four run at once. A widget with `refresh_ms` reruns on that interval; one
//! without runs once each time it becomes visible. Each run is a one-shot
//! observed shell (capped output, timeout, process-group cleanup) reusing
//! [`crate::shell::spawn_active`].

use std::collections::{HashMap, HashSet};
use std::time::{Duration, Instant};

use egui::Context;

use crate::shell::{self, ShellRequest};

/// Key of a widget: the menu id plus the item index inside that menu.
pub type WidgetKey = (String, usize);

const MAX_CONCURRENT: usize = 4;
const DEFAULT_TIMEOUT_MS: u64 = 5000;
const MAX_VALUE_CHARS: usize = 32;

/// A visible widget to keep fresh.
#[derive(Clone)]
pub struct WidgetSpec {
    pub key: WidgetKey,
    pub request: ShellRequest,
    pub refresh_ms: Option<u64>,
}

struct WidgetSlot {
    active: Option<shell::Active>,
    value: Option<String>,
    refresh: Option<Duration>,
    due: Option<Instant>,
    scheduled: Option<Instant>,
}

#[derive(Default)]
pub struct WidgetRuntime {
    slots: HashMap<WidgetKey, WidgetSlot>,
}

impl WidgetRuntime {
    pub fn new() -> WidgetRuntime {
        WidgetRuntime::default()
    }

    /// Latest value for display; `None` means not loaded yet.
    pub fn value(&self, key: &WidgetKey) -> Option<&str> {
        self.slots.get(key).and_then(|slot| slot.value.as_deref())
    }

    /// Value shown in a tile, with a loading placeholder before the first run.
    pub fn display(&self, key: &WidgetKey) -> &str {
        self.value(key).unwrap_or("…")
    }

    /// Drain finished runs and schedule their refreshes.
    pub fn drain(&mut self) {
        for slot in self.slots.values_mut() {
            let outcome = {
                let Some(active) = slot.active.as_ref() else {
                    continue;
                };
                let mut guard = active.outcome.lock().unwrap_or_else(|e| e.into_inner());
                guard.take()
            };
            let Some(outcome) = outcome else {
                continue;
            };
            slot.value = Some(format_widget(&outcome));
            slot.active = None;
            slot.due = slot.refresh.map(|interval| Instant::now() + interval);
            slot.scheduled = None;
        }
    }

    /// Syncs running widgets with the currently visible set.
    pub fn sync_visible(&mut self, ctx: &Context, specs: &[WidgetSpec]) {
        let now = Instant::now();
        let visible: HashSet<&WidgetKey> = specs.iter().map(|spec| &spec.key).collect();
        for (key, slot) in &mut self.slots {
            if !visible.contains(key) {
                slot.active = None;
                slot.due = Some(now);
                slot.scheduled = None;
            }
        }

        let mut running = self
            .slots
            .values()
            .filter(|slot| slot.active.is_some())
            .count();

        for spec in specs {
            let slot = self
                .slots
                .entry(spec.key.clone())
                .or_insert_with(|| WidgetSlot {
                    active: None,
                    value: None,
                    refresh: None,
                    due: Some(now),
                    scheduled: None,
                });
            slot.refresh = spec.refresh_ms.map(Duration::from_millis);
            if slot.active.is_some() {
                continue;
            }
            let Some(due) = slot.due else {
                continue;
            };
            if due > now {
                if slot.scheduled != Some(due) {
                    ctx.request_repaint_after(due.saturating_duration_since(now));
                    slot.scheduled = Some(due);
                }
                continue;
            }
            if running >= MAX_CONCURRENT {
                continue;
            }
            let mut request = spec.request.clone();
            request.view = false;
            request.timeout_ms = request.timeout_ms.or(Some(DEFAULT_TIMEOUT_MS));
            match shell::spawn_active(&request, ctx) {
                Ok(active) => {
                    slot.active = Some(active);
                    slot.due = None;
                    slot.scheduled = None;
                    running += 1;
                }
                Err(_) => {
                    slot.value = Some("error".to_owned());
                    slot.due = spec.refresh_ms.map(|ms| now + Duration::from_millis(ms));
                    slot.scheduled = None;
                }
            }
        }
    }

    /// Forces one widget to rerun immediately (widget activation).
    pub fn refresh_now(&mut self, key: &WidgetKey) {
        if let Some(slot) = self.slots.get_mut(key) {
            slot.active = None;
            slot.due = Some(Instant::now());
            slot.scheduled = None;
        }
    }

    /// Drops every run and cached value (leaving menu mode / `:menu`).
    pub fn clear(&mut self) {
        self.slots.clear();
    }
}

fn format_widget(outcome: &shell::Outcome) -> String {
    let text = if outcome.timed_out {
        "timed out".to_owned()
    } else if outcome.success() {
        let line = first_non_empty_line(&outcome.stdout);
        if line.is_empty() {
            "—".to_owned()
        } else {
            line
        }
    } else {
        let line = first_non_empty_line(&outcome.stderr);
        if line.is_empty() {
            shell::headline(outcome)
        } else {
            line
        }
    };
    truncate(&text, MAX_VALUE_CHARS)
}

fn first_non_empty_line(text: &str) -> String {
    text.lines()
        .map(str::trim)
        .find(|line| !line.is_empty())
        .unwrap_or("")
        .to_owned()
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
    use crate::shell::Outcome;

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
    fn format_uses_first_nonempty_stdout_line() {
        assert_eq!(
            format_widget(&outcome("\nhello\nworld\n", "", Some(0))),
            "hello"
        );
    }

    #[test]
    fn format_uses_stderr_line_for_failure() {
        assert_eq!(
            format_widget(&outcome("out\n", "\nerr line\nmore\n", Some(1))),
            "err line"
        );
    }

    #[test]
    fn format_falls_back_for_empty_and_timeout() {
        assert_eq!(format_widget(&outcome("", "", Some(0))), "—");
        assert_eq!(
            format_widget(&outcome("", "", Some(2))),
            "command failed (exit 2)"
        );
        let mut timed = outcome("", "", None);
        timed.timed_out = true;
        assert_eq!(format_widget(&timed), "timed out");
    }

    #[test]
    fn format_truncates_long_values() {
        let long = "x".repeat(80);
        let text = format_widget(&outcome(&long, "", Some(0)));
        assert_eq!(text.chars().count(), MAX_VALUE_CHARS + 1);
        assert!(text.ends_with('…'));
    }

    fn request(command: &str) -> ShellRequest {
        ShellRequest {
            command: command.to_owned(),
            selection: "Widget".to_owned(),
            query: String::new(),
            timeout_ms: Some(5000),
            view: false,
        }
    }

    #[test]
    fn runtime_runs_visible_widget_and_drains_value() {
        let ctx = Context::default();
        let mut runtime = WidgetRuntime::new();
        let key = ("main".to_owned(), 0);
        let specs = [WidgetSpec {
            key: key.clone(),
            request: request("echo 42"),
            refresh_ms: None,
        }];
        runtime.sync_visible(&ctx, &specs);
        let deadline = Instant::now() + Duration::from_secs(5);
        loop {
            runtime.drain();
            if runtime.value(&key).is_some() {
                break;
            }
            assert!(Instant::now() < deadline, "widget did not finish in time");
            std::thread::sleep(Duration::from_millis(10));
        }
        assert_eq!(runtime.value(&key), Some("42"));
    }

    #[test]
    fn hidden_widget_stops_its_active_run() {
        let ctx = Context::default();
        let mut runtime = WidgetRuntime::new();
        let key = ("main".to_owned(), 0);
        let specs = [WidgetSpec {
            key: key.clone(),
            request: request("sleep 30"),
            refresh_ms: None,
        }];
        runtime.sync_visible(&ctx, &specs);
        assert!(runtime.slots[&key].active.is_some());
        runtime.sync_visible(&ctx, &[]);
        assert!(runtime.slots[&key].active.is_none());
    }
}
