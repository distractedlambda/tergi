//! A tool's time on the terminal: what every tool's main loop does with
//! the terminal, whatever it shows.

use anyhow::{Context as _, Result};
use crossterm::event::{Event, MouseEventKind};
use crossterm::execute;
use crossterm::terminal::{BeginSynchronizedUpdate, EndSynchronizedUpdate};
use ratatui::Frame;
use tokio::signal::unix::{Signal, SignalKind, signal};

use super::parse::Input;
use super::reader::Reader;
use super::{ANSWER_WAIT, Mouse, Term, Took};
use crate::resume::Reporter;

/// How much of a burst goes into one frame at most, so that a mouse that
/// never stops can't keep the screen from changing.
const BURST: usize = 1000;

/// Whether `e` is the mouse moving, with or without a button down, or a
/// step of its wheel.
fn is_motion(e: &Event) -> bool {
    matches!(
        e,
        Event::Mouse(m) if !matches!(m.kind, MouseEventKind::Down(_) | MouseEventKind::Up(_))
    )
}

/// The terminal while a tool has it, from `start` until this is dropped.
pub struct Session {
    term: Term,
    input: Reader,
    winch: Signal,
    /// Tells the terminal how to bring the tool back.
    resume: Option<Reporter>,
    /// The title and the pointer's shape that the terminal last got.
    title: Option<String>,
    pointer: &'static str,
}

impl Session {
    /// Take the terminal, and give it back if the tool panics.
    pub fn start(mouse: Mouse) -> Result<Session> {
        let winch = signal(SignalKind::window_change())?;
        super::install_panic_hook();
        let term = super::setup(mouse).context("could not set up the terminal")?;
        let input = Reader::start().map_err(|e| {
            super::restore();
            anyhow::Error::from(e).context("could not read from the terminal")
        })?;
        Ok(Session {
            term,
            input,
            winch,
            resume: None,
            title: None,
            pointer: "default",
        })
    }

    /// Ask the terminal for its colors, and wait for them for a moment, so
    /// that the next frame can be drawn in them. If they come later,
    /// `next` gives them.
    pub async fn colors(&mut self) -> Result<Took> {
        self.input.ask(true);
        Ok(match self.input.wait_for_answers(ANSWER_WAIT).await? {
            Some(a) => Took::Colors(super::answered(&mut self.input, &a)?),
            None => Took::Nothing,
        })
    }

    /// Tell the terminal how to bring the tool back, now and each time the
    /// tool has been away.
    pub fn set_resume(&mut self, resume: Option<Reporter>) {
        self.resume = resume;
        self.report();
    }

    fn report(&self) {
        if let Some(r) = &self.resume {
            super::write_raw(&r.report());
        }
    }

    /// Draw a frame, which the terminal shows all at once.
    pub fn draw(&mut self, draw: impl FnOnce(&mut Frame)) -> Result<()> {
        execute!(self.term.backend_mut(), BeginSynchronizedUpdate)?;
        self.term.draw(draw)?;
        execute!(self.term.backend_mut(), EndSynchronizedUpdate)?;
        Ok(())
    }

    /// Set the terminal's title and the pointer's shape, if they changed.
    pub fn show(&mut self, title: Option<String>, pointer: &'static str) {
        if title != self.title {
            super::set_title(title.as_deref());
            self.title = title;
        }
        if pointer != self.pointer {
            super::set_pointer(pointer);
            self.pointer = pointer;
        }
    }

    /// The next thing that comes from the terminal, or its new size, as an
    /// event. A `select!` can drop this without losing anything.
    pub async fn next(&mut self) -> Result<Took> {
        tokio::select! {
            i = self.input.next() => {
                super::take(&mut self.input, i.context("could not read from the terminal")?)
            }
            Some(()) = self.winch.recv() => {
                let (w, h) = crossterm::terminal::size()?;
                Ok(Took::Event(Event::Resize(w, h)))
            }
        }
    }

    /// All that a main loop should handle before it draws again, after
    /// `next` gave `first`. When that's the mouse moving or its wheel,
    /// it's every such event that has come since, so that a burst of them
    /// costs one frame.
    ///
    /// Anything else gets a frame of its own. Keys and clicks act on what
    /// is on screen, and some of that is only worked out while drawing,
    /// such as what can be clicked and how far a list can scroll. They can
    /// also quit, or give the terminal to an editor that should get the
    /// input after them.
    pub fn burst(&mut self, first: Took) -> Result<Vec<Took>> {
        let moving = matches!(&first, Took::Event(e) if is_motion(e));
        let mut burst = vec![first];
        while moving && burst.len() < BURST {
            // Answers and reports can come in between. They aren't the
            // user's, so they don't end the burst.
            let more = self.input.next_if(|i| match i {
                Input::Event(e) => is_motion(e),
                Input::Scheme(_) | Input::Answers(_) => true,
            });
            match more.context("could not read from the terminal")? {
                Some(i) => burst.push(super::take(&mut self.input, i)?),
                None => break,
            }
        }
        Ok(burst)
    }

    /// Give the terminal to something else, such as an editor, while
    /// `work` runs. This gives what came of it, and the terminal's colors
    /// (`colors`), which may have changed in the meantime.
    pub async fn away<T>(&mut self, work: impl Future<Output = T>) -> Result<(T, Took)> {
        // So that we don't take keys meant for the other program.
        self.input.stop();
        super::restore();
        let done = work.await;
        super::resume(&mut self.term)?;
        // The other program may have told the terminal how to bring it
        // back in our place.
        self.report();
        self.input.resume()?;
        // Restoring the terminal gave back its title and its pointer.
        self.title = None;
        self.pointer = "default";
        Ok((done, self.colors().await?))
    }

    /// Stop until the shell continues us, for Ctrl+Z.
    pub async fn suspend(&mut self) -> Result<Took> {
        let stop = async {
            let _ = signal_hook::low_level::raise(signal_hook::consts::SIGTSTP);
        };
        let ((), colors) = self.away(stop).await?;
        Ok(colors)
    }

    /// Leave the terminal because the user quit, so it shouldn't bring the
    /// tool back.
    pub fn quit(self) {
        if let Some(r) = &self.resume {
            super::write_raw(&r.clear());
        }
    }
}

impl Drop for Session {
    fn drop(&mut self) {
        self.input.stop();
        super::restore();
    }
}
