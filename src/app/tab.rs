//! What tergi shows on the terminal's tab: a title that names the
//! repository, its branch and what's going on in it, and a program status
//! (OSC 7501) that says whether tergi is working, done, failed or waiting
//! for the user. The main loop sends each of them when it changes.
//! `design/tabs.md` explains both.

use std::time::Duration;

use bstr::ByteSlice as _;

use super::{App, Busy, Refused};
use crate::git::rebase::{RepoState, Sequence};
use crate::program_status::{State, Status};

/// How long an operation runs before the title and the status show it.
/// Most operations, such as staging a line, take less, and showing those
/// would only make the tab flicker.
pub const SHOW_AFTER: Duration = Duration::from_millis(500);

/// How long an operation has to run for the status to say that it's done.
/// By then the user may have looked away. The end of a quicker one isn't
/// news.
pub const DONE_AFTER: Duration = Duration::from_secs(2);

/// The longest title we set, in bytes. Terminals cut titles much shorter
/// than this to fit the tab.
const MAX_TITLE: usize = 1024;

/// How an operation ended.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Finished {
    pub ok: bool,
    /// What happened, in one line.
    pub msg: String,
}

impl Finished {
    /// How the operation labeled `label` ended with `result`, after
    /// running for `took`, if the tab should say so: always for a failure,
    /// and for a success only if it took a while.
    pub fn after(
        label: &str,
        result: &anyhow::Result<String>,
        took: Option<Duration>,
    ) -> Option<Finished> {
        match result {
            // git refused, and tergi asks whether to force it
            // (`App::offer_force`). That isn't a failure.
            Err(e) if e.is::<Refused>() => None,
            Err(e) => Some(Finished {
                ok: false,
                msg: format!("{label} failed: {e:#}"),
            }),
            Ok(_) if took.is_none_or(|t| t < DONE_AFTER) => None,
            Ok(out) => {
                let last = out.trim().lines().last().unwrap_or("").trim();
                let msg = if last.is_empty() {
                    format!("{label} finished")
                } else {
                    format!("{label}: {last}")
                };
                Some(Finished { ok: true, msg })
            }
        }
    }
}

impl App {
    /// The terminal's title, or `None` if the settings say not to set one,
    /// such as `tergi: project (main) · rebasing 2/5 · 1 conflict`, or
    /// `terdiff: old.rs → new.rs`.
    pub fn title(&self) -> Option<String> {
        if !self.cfg.terminal_title {
            return None;
        }
        if let Some(t) = &self.terdiff {
            return Some(crate::util::one_line(&t.paths.title(), MAX_TITLE));
        }
        let name = self.repo.workdir.file_name().map_or_else(
            || self.repo.workdir.to_string_lossy(),
            |n| n.to_string_lossy(),
        );
        let mut title = format!("tergi: {name}");
        if let Some(branch) = self.title_branch() {
            title.push_str(&format!(" ({branch})"));
        }
        match &self.repo_state {
            RepoState::Rebase {
                step: Some(step),
                total: Some(total),
                ..
            } => title.push_str(&format!(" · rebasing {step}/{total}")),
            RepoState::Rebase { .. } => title.push_str(" · rebasing"),
            RepoState::Am {
                step: Some(step),
                total: Some(total),
            } => title.push_str(&format!(" · applying patches {step}/{total}")),
            RepoState::Am { .. } => title.push_str(" · applying patches"),
            RepoState::Merge => title.push_str(" · merging"),
            RepoState::CherryPick(_) => title.push_str(" · cherry-picking"),
            RepoState::Revert(_) => title.push_str(" · reverting"),
            RepoState::Clean => {}
        }
        match self.conflicts() {
            0 => {}
            1 => title.push_str(" · 1 conflict"),
            n => title.push_str(&format!(" · {n} conflicts")),
        }
        if let Some(op) = self.shown_op() {
            title.push_str(&format!(" · {}…", op.label));
        }
        Some(crate::util::one_line(&title, MAX_TITLE))
    }

    /// The branch for the title. During a rebase, HEAD is detached, so it's
    /// the branch being rebased. Before the refs load, it's the branch that
    /// the working directory's status names, if that loaded first, which
    /// is also how an unborn branch gets its name.
    fn title_branch(&self) -> Option<String> {
        if let RepoState::Rebase {
            head_name: Some(h), ..
        } = &self.repo_state
            && h != "detached HEAD"
        {
            return Some(h.to_str_lossy().into_owned());
        }
        match (&self.refs.head_branch, self.refs.head) {
            (Some(b), _) => Some(b.to_str_lossy().into_owned()),
            (None, Some(h)) => Some(format!("detached at {}", h.short())),
            (None, None) => self
                .workdir
                .as_ref()
                .and_then(|w| w.status.branch.as_ref())
                .map(|b| b.to_str_lossy().into_owned()),
        }
    }

    fn conflicts(&self) -> usize {
        self.workdir
            .as_ref()
            .map_or(0, |w| w.status.conflicted().count())
    }

    /// The running operation, once it has run long enough to show.
    fn shown_op(&self) -> Option<&Busy> {
        self.busy
            .as_ref()
            .filter(|b| b.since.elapsed() >= SHOW_AFTER)
    }

    /// What to tell the terminal that tergi is doing. A running operation
    /// comes first, then a failure the user hasn't seen, then a rebase or
    /// merge that waits for the user, then an operation that finished
    /// while the user may have been away.
    pub fn program_status(&self) -> Status {
        if let Some(op) = self.shown_op() {
            let (phase, progress) = git_progress(&op.progress);
            let msg = match phase {
                Some(phase) => format!("{}: {phase}", op.label),
                None => op.label.clone(),
            };
            return Status {
                state: State::Working,
                progress,
                msg,
            };
        }
        if let Some(f) = &self.finished
            && !f.ok
        {
            return Status::new(State::Error, &f.msg);
        }
        if !matches!(self.repo_state, RepoState::Clean) {
            return Status::new(State::Blocked, self.repo_state_text());
        }
        match &self.finished {
            Some(f) => Status::new(State::Done, &f.msg),
            None => Status::default(),
        }
    }

    /// What's in progress in the repository, such as `Rebase in progress
    /// on main (step 2 of 5), stopped at 1a2b3c4. 1 file with
    /// conflicts.`, or nothing.
    pub fn repo_state_text(&self) -> String {
        let mut text = match &self.repo_state {
            RepoState::Rebase {
                head_name,
                step,
                total,
                stopped,
            } => {
                let mut s = "Rebase in progress".to_string();
                if let Some(h) = head_name {
                    s.push_str(&format!(" on {h}"));
                }
                if let (Some(a), Some(b)) = (step, total) {
                    s.push_str(&format!(" (step {a} of {b})"));
                }
                if let Some(st) = stopped {
                    s.push_str(&format!(", stopped at {}", &st[..st.len().min(7)]));
                }
                s
            }
            RepoState::Am { step, total } => {
                let mut s = "git am in progress".to_string();
                if let (Some(a), Some(b)) = (step, total) {
                    s.push_str(&format!(" (patch {a} of {b})"));
                }
                s
            }
            RepoState::Merge => "Merge in progress".into(),
            RepoState::CherryPick(s) => format!("Cherry-pick in progress{}", left(*s, "pick")),
            RepoState::Revert(s) => format!("Revert in progress{}", left(*s, "revert")),
            RepoState::Clean => String::new(),
        };
        let conflicts = self.conflicts();
        if conflicts > 0 {
            text.push_str(&format!(
                ". {conflicts} file{} with conflicts.",
                if conflicts == 1 { "" } else { "s" }
            ));
        }
        text
    }
}

/// What to add about the commits that are left when the one that a
/// cherry-pick or revert stopped at is already committed. Nothing else on
/// the screen says then why the operation isn't over.
fn left(sequence: Sequence, verb: &str) -> String {
    match sequence {
        Sequence::Stopped | Sequence::Between { left: 0 } => String::new(),
        Sequence::Between { left: 1 } => format!(", 1 commit left to {verb}"),
        Sequence::Between { left } => format!(", {left} commits left to {verb}"),
    }
}

/// The phase and the percentage in a line of git's progress output, such
/// as `Writing objects` and 45 in `Writing objects:  45% (9/20), 1.2 MiB`.
/// Lines without a percentage give neither, because the counts in them
/// change all the time, and each change would be another report.
fn git_progress(line: &str) -> (Option<&str>, Option<u8>) {
    let Some(pct) = line.find('%') else {
        return (None, None);
    };
    let digits = line[..pct]
        .bytes()
        .rev()
        .take_while(u8::is_ascii_digit)
        .count();
    let Ok(n) = line[pct - digits..pct].parse::<u8>() else {
        return (None, None);
    };
    let phase = line[..pct - digits].trim_end().trim_end_matches(':').trim();
    ((!phase.is_empty()).then_some(phase), Some(n.min(100)))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn git_progress_lines() {
        assert_eq!(
            git_progress("Writing objects:  45% (9/20), 1.20 MiB | 2.00 MiB/s"),
            (Some("Writing objects"), Some(45))
        );
        assert_eq!(
            git_progress("remote: Compressing objects: 100% (3/3), done."),
            (Some("remote: Compressing objects"), Some(100))
        );
        assert_eq!(git_progress("Enumerating objects: 5, done."), (None, None));
        assert_eq!(git_progress("100%"), (None, Some(100)));
        assert_eq!(git_progress("a 1000% b"), (None, None));
        assert_eq!(git_progress("rate: %"), (None, None));
        assert_eq!(git_progress(""), (None, None));
    }

    #[test]
    fn finishing() {
        let slow = Some(DONE_AFTER);
        let quick = Some(DONE_AFTER - Duration::from_millis(1));
        let ok = |s: &str| Ok(s.to_owned());
        assert_eq!(Finished::after("Push", &ok("done"), quick), None);
        assert_eq!(
            Finished::after("Push", &ok("To origin\n main -> main\n"), slow),
            Some(Finished {
                ok: true,
                msg: "Push: main -> main".into()
            })
        );
        assert_eq!(
            Finished::after("Push", &ok("  \n"), slow).map(|f| f.msg),
            Some("Push finished".into())
        );
        // A failure always counts, however quick.
        let err = Err(anyhow::anyhow!("rejected").context("git push failed"));
        assert_eq!(
            Finished::after("Push", &err, Some(Duration::ZERO)),
            Some(Finished {
                ok: false,
                msg: "Push failed: git push failed: rejected".into()
            })
        );
        // A refusal that asks whether to force it doesn't, however slow.
        let refused = Err(Refused {
            why: "b isn't fully merged, so it wasn't deleted".into(),
            force: crate::app::Cmd::DeleteBranch("b".into(), true),
        }
        .into());
        assert_eq!(Finished::after("Delete branch", &refused, slow), None);
    }
}
