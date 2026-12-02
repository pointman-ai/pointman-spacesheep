//! What an agent is doing while it works on a page's message, on the page's Session tab (`spacesheep talk-steps create`).
//! The node says what each run of its agents is doing (`agent.run`). A message delivered to an agent is taken by its
//! next run, the first one that starts after delivery, so a run already going when it came isn't shown. That run's
//! activity becomes the page's step (`--text`), and its end is `--done`.

use std::collections::{BTreeMap, BTreeSet};

/// A step on the Session tab, at most (the CLI's limit).
pub const STEP_MAX: usize = 120;
/// A message no run has taken within this long is forgotten.
pub const WAIT_MAX: f64 = 3600.0;

/// A page's message: its session, and the message's id when the listen line gave one (`--reply-to`).
pub type Message = (String, Option<i64>);
/// One call to make: the page's message, and its step (None: `--done`).
pub type Call = (Message, Option<String>);

#[derive(Debug, Clone, Default)]
pub struct Progress {
    /// Each agent's runs going now, by handle.
    live: BTreeMap<String, BTreeSet<String>>,
    /// A message delivered to an agent and not taken yet, by handle: the page's session, the runs going as it came,
    /// and when.
    waiting: BTreeMap<String, (Message, BTreeSet<String>, f64)>,
    /// The run that took a page's message, by run.
    taken: BTreeMap<String, Message>,
}

impl Progress {
    /// A message on a page was delivered to `handle`.
    pub fn delivered(&mut self, handle: &str, message: Message, at: f64) {
        let before = self.live.get(handle).cloned().unwrap_or_default();
        self.waiting.insert(handle.to_string(), (message, before, at));
    }

    /// The node's `agent.run`: the call it makes, if the run works on a page's message.
    pub fn run(&mut self, handle: &str, run: &str, working: bool, activity: &str, at: f64) -> Option<Call> {
        self.waiting.retain(|_, w| at - w.2 < WAIT_MAX);
        if !working {
            if let Some(runs) = self.live.get_mut(handle) {
                runs.remove(run);
            }
            return self.taken.remove(run).map(|message| (message, None));
        }
        self.live.entry(handle.to_string()).or_default().insert(run.to_string());
        if !self.taken.contains_key(run) {
            match self.waiting.get(handle) {
                Some((_, before, _)) if !before.contains(run) => {
                    let (message, _, _) = self.waiting.remove(handle)?;
                    self.taken.insert(run.to_string(), message);
                }
                _ => return None,
            }
        }
        Some((self.taken[run].clone(), Some(step(activity))))
    }
}

/// The activity as a step: one line, cut to STEP_MAX, never read as a flag.
pub fn step(activity: &str) -> String {
    let line = activity.split_whitespace().collect::<Vec<_>>().join(" ");
    let line = line.trim_start_matches('-').trim_start();
    let line = if line.is_empty() { "Starting" } else { line };
    match line.chars().count() > STEP_MAX {
        true => format!("{}…", line.chars().take(STEP_MAX - 1).collect::<String>()),
        false => line.to_string(),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_next_run_after_a_message_shows_its_steps_and_its_end() {
        let (mut p, page): (_, Message) = (Progress::default(), ("s-page".into(), Some(7)));
        assert_eq!(p.run("scene", "run_1", true, "Reading", 0.0), None, "no message: nothing shown");
        p.delivered("scene", page.clone(), 1.0);
        assert_eq!(p.run("scene", "run_1", true, "Still on the old one", 2.0), None, "a run from before the message");
        assert_eq!(p.run("scene", "run_1", false, "", 3.0), None, "its end isn't the message's");
        assert_eq!(p.run("scene", "run_2", true, "", 4.0), Some((page.clone(), Some("Starting".into()))));
        assert_eq!(
            p.run("scene", "run_2", true, "Editing  intro.md\n", 5.0),
            Some((page.clone(), Some("Editing intro.md".into())))
        );
        assert_eq!(p.run("other", "run_9", true, "Elsewhere", 5.0), None, "another agent's run");
        assert_eq!(p.run("scene", "run_2", false, "", 6.0), Some((page, None)));
        assert_eq!(p.run("scene", "run_3", true, "Next", 7.0), None, "one message, one run");
    }

    #[test]
    fn a_message_no_run_takes_is_forgotten() {
        let mut p = Progress::default();
        p.delivered("scene", ("s-page".into(), None), 0.0);
        assert_eq!(p.run("scene", "run_1", true, "Late", WAIT_MAX + 1.0), None);
    }

    #[test]
    fn a_step_is_one_line_cut_and_never_a_flag() {
        assert_eq!(step("--done now"), "done now");
        let long = step(&"é".repeat(300));
        assert_eq!(long.chars().count(), STEP_MAX);
        assert!(long.ends_with('…'));
    }
}
