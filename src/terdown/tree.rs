//! The tree of the Markdown files in a folder, to pick one to read.
//!
//! It has the folders that Markdown files are in, and nothing else. What
//! is selected is kept by its path, not its row, since rows move as files
//! come and go.

use std::cmp::Ordering;
use std::collections::{BTreeSet, HashMap, HashSet};
use std::ffi::OsString;
use std::path::{Path, PathBuf};

use crossterm::event::{KeyCode, KeyEvent, KeyModifiers};

use super::find::Found;
use super::link::{is_readme, normalize};
use super::search::{ignores_case, lowercase};
use crate::ui::textarea::{Outcome, TextArea};

/// The Markdown files in a folder, and where the reader is among them.
pub struct Tree {
    /// The folder, as it was named, without `.` and `..` parts.
    pub root: PathBuf,
    /// What the folder is called.
    pub name: String,
    /// The Markdown files, by their paths from `root`, like every path
    /// here that isn't said to be otherwise.
    files: BTreeSet<PathBuf>,
    /// The repositories in the folder that were found so far. Each starts
    /// folded, the first time it's found.
    repos: HashSet<PathBuf>,
    folded: HashSet<PathBuf>,
    /// The rows of the folders that aren't folded, or of what the filter
    /// lets through.
    rows: Vec<Row>,
    /// The row the reader is at, and its path, once they went to one.
    /// Until then it's the first row, whatever that is.
    cursor: usize,
    selected: Option<PathBuf>,
    pub scroll: usize,
    /// How many rows the last frame had room for.
    height: usize,
    /// The files that a filter leaves, if there is one.
    pub filter: Option<Filter>,
    /// The filter being typed in the bar, after `/`.
    pub prompt: Option<Prompt>,
    listing: Listing,
}

/// A row of the tree.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Row {
    pub path: PathBuf,
    /// Its name. A folder with nothing but another folder in it shares a
    /// row with that one, as in `a/b`, and they fold and open as one.
    pub label: String,
    /// The outermost folder on the row, or `path` if it's the only one.
    top: PathBuf,
    /// How many folders it's in, by rows.
    pub depth: usize,
    pub kind: Kind,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Kind {
    File,
    Folder { open: bool },
}

impl Row {
    /// The files and folders on this row, from the innermost out.
    fn paths(&self) -> impl Iterator<Item = &Path> {
        self.path
            .ancestors()
            .take_while(|p| p.starts_with(&self.top))
    }
}

/// Shows only the files whose paths have some text in them.
pub struct Filter {
    pub query: String,
    /// The folders folded since the query changed. The tree's own are left
    /// alone, so that every file the filter finds shows.
    folded: HashSet<PathBuf>,
    /// How many files it found.
    pub found: usize,
}

pub struct Prompt {
    pub field: TextArea,
    /// What was selected and the filter before it, for cancelling.
    selected: Option<PathBuf>,
    before: Option<String>,
}

/// Where finding the files is at. One listing runs at a time.
#[derive(Default)]
struct Listing {
    /// Whether the files should be listed again, once no listing runs.
    wanted: bool,
    running: bool,
    /// Whether one has finished. The first one fills the tree as it goes,
    /// and later ones replace it once they're done, so that it doesn't
    /// flicker.
    done: bool,
    /// What a later listing found so far.
    files: BTreeSet<PathBuf>,
}

/// What the reader asked for in the tree.
#[derive(Debug, PartialEq, Eq)]
pub enum Act {
    Nothing,
    /// Open this file, by its path with `root` in it.
    Open(PathBuf),
    Quit,
}

/// The files and folders in a folder, by name.
#[derive(Default)]
struct Folder<'a> {
    files: Vec<&'a Path>,
    folders: HashMap<OsString, Folder<'a>>,
}

impl Tree {
    /// A tree of the folder `root`, with nothing in it yet.
    pub fn new(root: &Path) -> Tree {
        let full = std::path::absolute(root).unwrap_or_else(|_| root.to_path_buf());
        let full = normalize(&full);
        let name = full.file_name().map_or_else(
            || full.display().to_string(),
            |n| format!("{}/", n.to_string_lossy()),
        );
        Tree {
            root: normalize(root),
            name,
            files: BTreeSet::new(),
            repos: HashSet::new(),
            folded: HashSet::new(),
            rows: Vec::new(),
            cursor: 0,
            selected: None,
            scroll: 0,
            height: 0,
            filter: None,
            prompt: None,
            listing: Listing {
                wanted: true,
                ..Listing::default()
            },
        }
    }

    pub fn rows(&self) -> &[Row] {
        &self.rows
    }

    pub fn cursor(&self) -> usize {
        self.cursor
    }

    /// How many files there are.
    pub fn len(&self) -> usize {
        self.files.len()
    }

    pub fn is_empty(&self) -> bool {
        self.files.is_empty()
    }

    /// Whether files are still being looked for the first time.
    pub fn is_filling(&self) -> bool {
        !self.listing.done
    }

    /// List the files again.
    pub fn list(&mut self) {
        self.listing.wanted = true;
    }

    /// Whether to start listing the files now. The caller then has to pass
    /// what it finds to `found`, and call `listed` at the end.
    pub fn start_listing(&mut self) -> bool {
        let l = &mut self.listing;
        if !l.wanted || l.running {
            return false;
        }
        l.wanted = false;
        l.running = true;
        l.files.clear();
        true
    }

    pub fn found(&mut self, found: Found) {
        for r in found.repos {
            if self.repos.insert(r.clone()) {
                self.folded.insert(r);
            }
        }
        if self.listing.done {
            self.listing.files.extend(found.files);
        } else {
            self.files.extend(found.files);
            self.rebuild();
        }
    }

    pub fn listed(&mut self) {
        let l = &mut self.listing;
        l.running = false;
        if l.done {
            self.files = std::mem::take(&mut l.files);
            self.rebuild();
        }
        self.listing.done = true;
    }

    /// The folders that files were found in, and `root`, by their paths
    /// with `root` in them, which are the ones to watch.
    pub fn folders(&self) -> Vec<PathBuf> {
        let mut dirs: HashSet<&Path> = HashSet::from([Path::new("")]);
        for f in &self.files {
            // The folders of one that is already there are there too.
            for dir in f.ancestors().skip(1) {
                if !dirs.insert(dir) {
                    break;
                }
            }
        }
        dirs.into_iter().map(|d| self.full(d)).collect()
    }

    /// Every file, in the order of the tree, with `root` in its path.
    pub fn in_order(&self) -> Vec<PathBuf> {
        let mut rows = Vec::new();
        push_rows(
            &self.sort(None),
            Path::new(""),
            0,
            &HashSet::new(),
            &mut rows,
        );
        rows.iter()
            .filter(|r| r.kind == Kind::File)
            .map(|r| self.full(&r.path))
            .collect()
    }

    fn full(&self, path: &Path) -> PathBuf {
        normalize(&self.root.join(path))
    }

    /// The files by folder, only those that `query` finds if there is one.
    fn sort(&self, query: Option<&str>) -> Folder<'_> {
        let fold = query.is_some_and(ignores_case);
        let fix = |s: &str| {
            let mut out = String::new();
            if fold {
                lowercase(s, &mut out);
            } else {
                out.push_str(s);
            }
            out
        };
        let query = query.map(fix);
        let mut top = Folder::default();
        for f in &self.files {
            if query
                .as_ref()
                .is_some_and(|q| !fix(&f.to_string_lossy()).contains(q.as_str()))
            {
                continue;
            }
            let mut at = &mut top;
            for c in f.parent().into_iter().flat_map(Path::components) {
                at = at.folders.entry(c.as_os_str().to_owned()).or_default();
            }
            at.files.push(f);
        }
        top
    }

    /// Make the rows again, after the files, the folds or the filter
    /// changed. What's selected stays selected, and at the same height on
    /// screen. If it has no row now, the folder it's in is selected.
    fn rebuild(&mut self) {
        let mut rows = Vec::new();
        let folded = self.filter.as_ref().map_or(&self.folded, |f| &f.folded);
        let sorted = self.sort(self.filter.as_ref().map(|f| f.query.as_str()));
        push_rows(&sorted, Path::new(""), 0, folded, &mut rows);
        let found = sorted.count();
        self.rows = rows;
        if let Some(f) = &mut self.filter {
            f.found = found;
        }
        let old = self.cursor;
        if let Some(s) = &self.selected {
            let row = s
                .ancestors()
                .take_while(|p| !p.as_os_str().is_empty())
                .find_map(|p| self.row_of(p));
            self.cursor = row.unwrap_or(old);
        }
        self.cursor = self.cursor.min(self.rows.len().saturating_sub(1));
        self.scroll = (self.scroll + self.cursor).saturating_sub(old);
        self.clamp();
    }

    /// The row that the file or folder at `path` is on.
    fn row_of(&self, path: &Path) -> Option<usize> {
        self.rows.iter().position(|r| r.paths().any(|p| p == path))
    }

    /// Get ready to draw `height` rows.
    pub fn layout(&mut self, height: u16) {
        let height = usize::from(height);
        if height != self.height {
            // A row that was on screen stays there.
            let shown = (self.scroll..self.scroll + self.height).contains(&self.cursor);
            self.height = height;
            if shown || self.scroll == 0 {
                self.reveal();
            }
        }
        self.clamp();
    }

    pub fn max_scroll(&self) -> usize {
        self.rows.len().saturating_sub(self.height)
    }

    fn clamp(&mut self) {
        self.scroll = self.scroll.min(self.max_scroll());
    }

    pub fn scroll_by(&mut self, delta: isize) {
        self.scroll = self.scroll.saturating_add_signed(delta);
        self.clamp();
    }

    /// Scroll as little as it takes to have the selected row on screen.
    fn reveal(&mut self) {
        let last = self.cursor.saturating_sub(self.height.saturating_sub(1));
        self.scroll = self.scroll.clamp(last, self.cursor);
        self.clamp();
    }

    fn go(&mut self, row: usize) {
        self.cursor = row.min(self.rows.len().saturating_sub(1));
        self.selected = self.rows.get(self.cursor).map(|r| r.path.clone());
        self.reveal();
    }

    fn go_by(&mut self, delta: isize) {
        self.go(self.cursor.saturating_add_signed(delta));
    }

    /// Select the file at `path`, which has `root` in it, if it's in the
    /// tree and the filter lets it through, and open the folders it's in.
    pub fn select(&mut self, path: &Path) {
        let inside = if self.root == Path::new(".") {
            Ok(path)
        } else {
            path.strip_prefix(&self.root)
        };
        if let Ok(p) = inside
            && self.files.contains(p)
        {
            self.unfold(p);
            if let Some(i) = self.row_of(p) {
                self.go(i);
            }
        }
    }

    /// The folds in effect: the filter's while there is one.
    fn folds(&mut self) -> &mut HashSet<PathBuf> {
        match &mut self.filter {
            Some(f) => &mut f.folded,
            None => &mut self.folded,
        }
    }

    /// Open the folders that `path` is in, until it has a row.
    fn unfold(&mut self, path: &Path) {
        while self.row_of(path).is_none() {
            let folded = path
                .ancestors()
                .find_map(|p| self.row_of(p))
                .map(|i| self.rows[i].clone())
                .filter(|r| r.kind == Kind::Folder { open: false });
            let Some(row) = folded else {
                return;
            };
            self.set_open(&row, true);
        }
    }

    /// Fold the folder on `row`, or open it. If several folders share the
    /// row, this goes for each of them. So when files come and the row is
    /// split up, the folders that it's split into are as it was.
    fn set_open(&mut self, row: &Row, open: bool) {
        let folds = self.folds();
        for dir in row.paths() {
            if open {
                folds.remove(dir);
            } else {
                folds.insert(dir.to_path_buf());
            }
        }
        self.rebuild();
    }

    /// Fold every folder, or open them all if they are.
    fn fold_all(&mut self) {
        let dirs: HashSet<PathBuf> = self
            .files
            .iter()
            .flat_map(|f| f.ancestors().skip(1))
            .filter(|d| !d.as_os_str().is_empty())
            .map(Path::to_path_buf)
            .collect();
        let any_open = self
            .rows
            .iter()
            .any(|r| r.kind == Kind::Folder { open: true });
        *self.folds() = if any_open { dirs } else { HashSet::new() };
        self.rebuild();
        self.go(self.cursor);
    }

    /// Open the file at `row`, or fold the folder there or open it.
    pub fn activate(&mut self, row: usize) -> Act {
        let Some(r) = self.rows.get(row).cloned() else {
            return Act::Nothing;
        };
        self.go(row);
        match r.kind {
            Kind::File => return Act::Open(self.full(&r.path)),
            Kind::Folder { open } => self.set_open(&r, !open),
        }
        Act::Nothing
    }

    pub fn key(&mut self, k: KeyEvent) -> Act {
        if self.prompt.is_some() {
            return self.prompt_key(k);
        }
        if self.move_key(k) {
            return Act::Nothing;
        }
        let height = isize::try_from(self.height).unwrap_or(isize::MAX).max(1);
        let half = (height / 2).max(1);
        if k.modifiers.contains(KeyModifiers::CONTROL) {
            match k.code {
                KeyCode::Char('f') => self.go_by(height),
                KeyCode::Char('b') => self.go_by(-height),
                KeyCode::Char('d') => self.go_by(half),
                KeyCode::Char('u') => self.go_by(-half),
                KeyCode::Char('e') => self.scroll_by(1),
                KeyCode::Char('y') => self.scroll_by(-1),
                KeyCode::Home => self.go(0),
                KeyCode::End => self.go(usize::MAX),
                _ => {}
            }
            return Act::Nothing;
        }
        let row = self.rows.get(self.cursor).cloned();
        match k.code {
            KeyCode::Char('q' | 'Q') => return Act::Quit,
            KeyCode::Esc => {
                if self.filter.is_none() {
                    return Act::Quit;
                }
                self.set_filter(None);
                self.show_selected();
            }
            KeyCode::Enter => return self.activate(self.cursor),
            KeyCode::Char('/') => {
                let before = self.filter.as_ref().map(|f| f.query.clone());
                self.prompt = Some(Prompt {
                    field: TextArea::with_text(false, before.as_deref().unwrap_or_default()),
                    selected: self.selected.clone(),
                    before,
                });
            }
            KeyCode::Char('j') => self.go_by(1),
            KeyCode::Char('k') => self.go_by(-1),
            KeyCode::Char(' ' | 'f') => self.go_by(height),
            KeyCode::Char('b') => self.go_by(-height),
            KeyCode::Char('d') => self.go_by(half),
            KeyCode::Char('u') => self.go_by(-half),
            KeyCode::Char('g' | '<') | KeyCode::Home => self.go(0),
            KeyCode::Char('G' | '>') | KeyCode::End => self.go(usize::MAX),
            KeyCode::Char('l') | KeyCode::Right => match row.map(|r| r.kind) {
                // Into an open folder.
                Some(Kind::Folder { open: true }) => self.go_by(1),
                Some(_) => return self.activate(self.cursor),
                None => {}
            },
            KeyCode::Char('h') | KeyCode::Left => match row {
                Some(r) if r.kind == (Kind::Folder { open: true }) => {
                    self.go(self.cursor);
                    self.set_open(&r, false);
                }
                // Out to the folder it's in.
                Some(r) => {
                    let up = self.rows[..self.cursor]
                        .iter()
                        .rposition(|o| o.depth < r.depth);
                    if let Some(up) = up {
                        self.go(up);
                    }
                }
                None => {}
            },
            KeyCode::Char('Z') => self.fold_all(),
            KeyCode::Char('r') => self.list(),
            _ => {}
        }
        Act::Nothing
    }

    /// Handle the keys that move through the tree while a filter is being
    /// typed too.
    fn move_key(&mut self, k: KeyEvent) -> bool {
        let height = isize::try_from(self.height).unwrap_or(isize::MAX).max(1);
        let ctrl = k.modifiers.contains(KeyModifiers::CONTROL);
        match k.code {
            KeyCode::Down => self.go_by(1),
            KeyCode::Up => self.go_by(-1),
            KeyCode::Char('n') if ctrl => self.go_by(1),
            KeyCode::Char('p') if ctrl => self.go_by(-1),
            KeyCode::PageDown => self.go_by(height),
            KeyCode::PageUp => self.go_by(-height),
            _ => return false,
        }
        true
    }

    fn prompt_key(&mut self, k: KeyEvent) -> Act {
        if self.move_key(k) {
            return Act::Nothing;
        }
        let Some(p) = &mut self.prompt else {
            return Act::Nothing;
        };
        let ctrl = k.modifiers.contains(KeyModifiers::CONTROL);
        let outcome = match k.code {
            KeyCode::Char('c') if ctrl => Outcome::Cancel,
            KeyCode::Backspace if p.field.is_empty() => Outcome::Cancel,
            _ => p.field.handle_key(k),
        };
        match outcome {
            Outcome::Handled => self.typed(),
            // The file it went to is most likely the one the reader
            // looked for.
            Outcome::Submit => {
                self.prompt = None;
                if self.filter.is_some() {
                    return self.activate(self.cursor);
                }
            }
            Outcome::Cancel => {
                if let Some(p) = self.prompt.take() {
                    self.set_filter(p.before);
                    self.selected = p.selected;
                    self.show_selected();
                }
            }
            Outcome::Ignored => {}
        }
        Act::Nothing
    }

    /// Paste into the filter being typed.
    pub fn paste(&mut self, s: &str) {
        if let Some(p) = &mut self.prompt {
            p.field.paste(s);
            self.typed();
        }
    }

    /// Show what the filter finds as typed so far, and go to the first
    /// file.
    fn typed(&mut self) {
        let Some(p) = &self.prompt else {
            return;
        };
        let query = p.field.text();
        if self.filter.as_ref().map_or("", |f| &f.query) == query {
            return;
        }
        let selected = p.selected.clone();
        self.set_filter((!query.is_empty()).then_some(query));
        if self.filter.is_none() {
            self.selected = selected;
            self.show_selected();
            return;
        }
        let first = self.rows.iter().position(|r| r.kind == Kind::File);
        self.scroll = 0;
        self.go(first.unwrap_or(0));
    }

    fn set_filter(&mut self, query: Option<String>) {
        self.filter = query.map(|query| Filter {
            query,
            folded: HashSet::new(),
            found: 0,
        });
        self.rebuild();
    }

    /// Bring what's selected on screen, opening the folders it's in, or
    /// go to the top if nothing is.
    fn show_selected(&mut self) {
        if self.selected.is_none() {
            self.cursor = 0;
        }
        // What's selected may have a row already.
        self.rebuild();
        if let Some(s) = self.selected.clone() {
            self.unfold(&s);
        }
        self.reveal();
    }

    /// How many files the filter found of how many there are, or just how
    /// many there are.
    pub fn count(&self) -> String {
        let files = |n: usize| if n == 1 { "file" } else { "files" };
        let n = self.len();
        match &self.filter {
            Some(f) => format!("{} of {n} {}", f.found, files(n)),
            None => format!("{n} {}", files(n)),
        }
    }
}

impl Folder<'_> {
    fn count(&self) -> usize {
        self.files.len() + self.folders.values().map(Folder::count).sum::<usize>()
    }
}

/// Add the rows for what's in the folder at `path`: its README, the other
/// files, and then the folders, so that what a folder says about itself
/// comes before everything deeper.
fn push_rows(
    folder: &Folder,
    path: &Path,
    depth: usize,
    folded: &HashSet<PathBuf>,
    rows: &mut Vec<Row>,
) {
    let mut files: Vec<(bool, OsString, &Path)> = folder
        .files
        .iter()
        .map(|f| {
            (
                !is_readme(f),
                f.file_name().unwrap_or_default().to_owned(),
                *f,
            )
        })
        .collect();
    files.sort_by(|a, b| a.0.cmp(&b.0).then_with(|| by_name(&a.1, &b.1)));
    for (_, name, f) in files {
        rows.push(Row {
            path: f.to_path_buf(),
            top: f.to_path_buf(),
            label: name.to_string_lossy().into_owned(),
            depth,
            kind: Kind::File,
        });
    }
    let mut folders: Vec<(&OsString, &Folder)> = folder.folders.iter().collect();
    folders.sort_by(|a, b| by_name(a.0, b.0));
    for (name, mut inside) in folders {
        let top = path.join(name);
        let mut path = top.clone();
        let mut label = name.to_string_lossy().into_owned();
        // The row is folded if any of its folders is. They may have had
        // rows of their own before.
        let mut open = !folded.contains(&path);
        while inside.files.is_empty()
            && let Some((name, only)) = inside.folders.iter().next()
            && inside.folders.len() == 1
        {
            path.push(name);
            label.push('/');
            label.push_str(&name.to_string_lossy());
            open &= !folded.contains(&path);
            inside = only;
        }
        rows.push(Row {
            path: path.clone(),
            top,
            label,
            depth,
            kind: Kind::Folder { open },
        });
        if open {
            push_rows(inside, &path, depth + 1, folded, rows);
        }
    }
}

/// Names in alphabetical order, whatever their case.
fn by_name(a: &OsString, b: &OsString) -> Ordering {
    let lower = |s: &OsString| s.to_string_lossy().to_lowercase();
    lower(a).cmp(&lower(b)).then_with(|| a.cmp(b))
}

#[cfg(test)]
mod tests {
    use super::*;

    fn paths(files: &[&str]) -> Vec<PathBuf> {
        files.iter().map(PathBuf::from).collect()
    }

    fn list(t: &mut Tree, files: &[&str], repos: &[&str]) {
        t.list();
        assert!(t.start_listing());
        t.found(Found {
            files: paths(files),
            repos: paths(repos),
        });
        t.listed();
    }

    fn tree(files: &[&str]) -> Tree {
        let mut t = Tree::new(Path::new("docs"));
        list(&mut t, files, &[]);
        t.layout(20);
        t
    }

    fn key(t: &mut Tree, code: KeyCode) -> Act {
        t.key(KeyEvent::from(code))
    }

    fn keys(t: &mut Tree, keys: &str) {
        for c in keys.chars() {
            assert_eq!(key(t, KeyCode::Char(c)), Act::Nothing);
        }
    }

    /// The rows as text, with `>` at the selected one.
    fn rows(t: &Tree) -> Vec<String> {
        t.rows()
            .iter()
            .enumerate()
            .map(|(i, r)| {
                let at = if i == t.cursor() { ">" } else { " " };
                let mark = match r.kind {
                    Kind::File => "",
                    Kind::Folder { open: true } => "- ",
                    Kind::Folder { open: false } => "+ ",
                };
                format!("{at}{}{mark}{}", "  ".repeat(r.depth), r.label)
            })
            .collect()
    }

    fn selected(t: &Tree) -> &str {
        &t.rows()[t.cursor()].label
    }

    #[test]
    fn puts_the_readme_first_and_folders_last() {
        let t = tree(&[
            "b.md",
            "Alpha.md",
            "README.md",
            "sub/z.md",
            "dev/deep/er/x.md",
            "dev/deep/er/readme.markdown",
        ]);
        assert_eq!(
            rows(&t),
            [
                ">README.md",
                " Alpha.md",
                " b.md",
                " - dev/deep/er",
                "   readme.markdown",
                "   x.md",
                " - sub",
                "   z.md",
            ]
        );
        assert_eq!(
            t.in_order()[3..5],
            paths(&["docs/dev/deep/er/readme.markdown", "docs/dev/deep/er/x.md"])
        );
        let mut folders = t.folders();
        folders.sort();
        assert_eq!(
            folders,
            paths(&[
                "docs",
                "docs/dev",
                "docs/dev/deep",
                "docs/dev/deep/er",
                "docs/sub"
            ])
        );
    }

    #[test]
    fn folds_and_opens() {
        let mut t = tree(&["a.md", "sub/b.md", "sub/in/c.md"]);
        assert_eq!(key(&mut t, KeyCode::Enter), Act::Open("docs/a.md".into()));
        // Out of a file to its folder, and then fold it.
        keys(&mut t, "Gh");
        assert_eq!(selected(&t), "in");
        keys(&mut t, "hh");
        assert_eq!(selected(&t), "sub");
        keys(&mut t, "h");
        assert_eq!(rows(&t), [" a.md", ">+ sub"]);
        // Its folders are still as they were.
        keys(&mut t, "l");
        assert_eq!(rows(&t), [" a.md", ">- sub", "   b.md", "   + in"]);
        keys(&mut t, "l");
        assert_eq!(
            key(&mut t, KeyCode::Char('l')),
            Act::Open("docs/sub/b.md".into())
        );
        // All of them.
        keys(&mut t, "Z");
        assert_eq!(rows(&t), [" a.md", ">+ sub"]);
        keys(&mut t, "Z");
        assert_eq!(t.rows().len(), 5);
        assert_eq!(key(&mut t, KeyCode::Esc), Act::Quit);
    }

    #[test]
    fn a_chain_of_folders_folds_as_one() {
        let all = [">- a/b/c", "   x.md"];
        let mut t = tree(&["a/b/c/x.md"]);
        for (close, open) in [("Z", "l"), ("Z", "Z"), ("h", "l"), ("h", "Z")] {
            keys(&mut t, close);
            assert_eq!(rows(&t), [">+ a/b/c"]);
            keys(&mut t, open);
            assert_eq!(rows(&t), all);
        }
        for _ in 0..3 {
            assert_eq!(key(&mut t, KeyCode::Enter), Act::Nothing);
            assert_eq!(rows(&t), [">+ a/b/c"]);
            // A click.
            assert_eq!(t.activate(0), Act::Nothing);
            assert_eq!(rows(&t), all);
        }
        // Going to a file opens all of it too.
        keys(&mut t, "Z");
        t.select(Path::new("docs/a/b/c/x.md"));
        assert_eq!(rows(&t), [" - a/b/c", ">  x.md"]);

        // The filter has folds of its own.
        keys(&mut t, "Z/x");
        key(&mut t, KeyCode::Up);
        key(&mut t, KeyCode::Enter);
        assert_eq!(rows(&t), [">+ a/b/c"]);
        key(&mut t, KeyCode::Enter);
        assert_eq!(rows(&t), all);
        // The folder that's selected is shown, but not opened.
        key(&mut t, KeyCode::Esc);
        assert_eq!(rows(&t), [">+ a/b/c"]);
        keys(&mut t, "l");
        assert_eq!(rows(&t), all);
    }

    #[test]
    fn a_chain_of_folders_changes_with_its_files() {
        let (chain, split) = (["a/b/c/x.md"], ["a/y.md", "a/b/c/x.md"]);
        let mut t = tree(&chain);
        keys(&mut t, "g");
        // An open one stays open.
        list(&mut t, &split, &[]);
        assert_eq!(rows(&t), [" - a", "   y.md", ">  - b/c", "     x.md"]);
        list(&mut t, &chain, &[]);
        assert_eq!(rows(&t), [">- a/b/c", "   x.md"]);
        // A folded one still takes up one row.
        keys(&mut t, "gh");
        list(&mut t, &split, &[]);
        assert_eq!(rows(&t), [">+ a"]);
        // The rows it became open one by one.
        keys(&mut t, "l");
        assert_eq!(rows(&t), [">- a", "   y.md", "   + b/c"]);
        // Folders that become one row are folded if any of them was, and
        // it opens at once. What was selected is part of it.
        list(&mut t, &chain, &[]);
        assert_eq!(rows(&t), [">+ a/b/c"]);
        // That only changes their folds once the reader opens it.
        list(&mut t, &split, &[]);
        assert_eq!(rows(&t), [">- a", "   y.md", "   + b/c"]);
        list(&mut t, &chain, &[]);
        keys(&mut t, "l");
        assert_eq!(rows(&t), [">- a/b/c", "   x.md"]);
        list(&mut t, &split, &[]);
        assert_eq!(t.rows().len(), 4);

        // A file's folder is selected without it, whatever row it's on.
        keys(&mut t, "gl");
        assert_eq!(selected(&t), "y.md");
        list(&mut t, &["README.md", "a/b/c/x.md"], &[]);
        assert_eq!(selected(&t), "a/b/c");
    }

    #[test]
    fn a_chain_to_a_repository_opens_at_once() {
        let mut t = tree(&[]);
        list(&mut t, &["a/repo/docs/x.md"], &["a/repo"]);
        assert_eq!(rows(&t), [">+ a/repo/docs"]);
        keys(&mut t, "l");
        assert_eq!(rows(&t), [">- a/repo/docs", "   x.md"]);
    }

    #[test]
    fn keeps_what_is_selected_as_files_come_and_go() {
        let mut t = tree(&["b.md", "c.md", "sub/d.md"]);
        t.layout(2);
        keys(&mut t, "j");
        assert_eq!((selected(&t), t.scroll), ("c.md", 0));
        // It stays at the same height on screen.
        list(&mut t, &["a.md", "b.md", "c.md", "sub/d.md"], &[]);
        assert_eq!((selected(&t), t.scroll), ("c.md", 1));
        // Without its file, the folder is next.
        keys(&mut t, "G");
        assert_eq!(selected(&t), "d.md");
        list(&mut t, &["a.md", "sub/e.md"], &[]);
        assert_eq!(selected(&t), "sub");
        list(&mut t, &["a.md"], &[]);
        assert_eq!(selected(&t), "a.md");
        list(&mut t, &[], &[]);
        assert!(t.rows().is_empty());
        assert_eq!(key(&mut t, KeyCode::Enter), Act::Nothing);
        keys(&mut t, "jkhlGgZ");
    }

    #[test]
    fn fills_as_files_are_found() {
        let mut t = Tree::new(Path::new("."));
        t.layout(10);
        assert!(t.start_listing());
        // Only one runs at a time, and one more after it.
        t.list();
        assert!(!t.start_listing());
        let found = |files: &[&str]| Found {
            files: paths(files),
            repos: Vec::new(),
        };
        t.found(found(&["b.md"]));
        assert!(t.is_filling());
        // The first row is selected until the reader goes to one.
        t.found(found(&["a.md"]));
        assert_eq!(rows(&t), [">a.md", " b.md"]);
        t.listed();
        assert!(!t.is_filling() && t.start_listing());
        // Later ones show once they're done.
        t.found(found(&["c.md"]));
        assert_eq!(t.rows().len(), 2);
        t.listed();
        assert_eq!(rows(&t), [">c.md"]);
        assert!(!t.start_listing());
    }

    #[test]
    fn repositories_start_folded() {
        let mut t = Tree::new(Path::new("."));
        t.layout(10);
        list(&mut t, &["one/a.md", "two/b.md"], &["one", "two"]);
        assert_eq!(rows(&t), [">+ one", " + two"]);
        // One that was opened stays open.
        keys(&mut t, "l");
        list(&mut t, &["one/a.md", "two/b.md"], &["one", "two"]);
        assert_eq!(rows(&t), [">- one", "   a.md", " + two"]);
        // Selecting a file opens its folder.
        t.select(Path::new("two/b.md"));
        assert_eq!(selected(&t), "b.md");
        t.select(Path::new("elsewhere.md"));
        assert_eq!(selected(&t), "b.md");
    }

    #[test]
    fn filters_by_path() {
        let mut t = tree(&["a.md", "Guide.md", "sub/guide.md", "sub/x.md", "z.md"]);
        keys(&mut t, "Gkk");
        // sub is folded, but the filter finds files in it.
        keys(&mut t, "h/guide");
        assert_eq!(rows(&t), [">Guide.md", " - sub", "   guide.md"]);
        assert_eq!(t.count(), "2 of 5 files");
        // Folders are part of it, and a capital letter makes case count.
        for _ in 0..5 {
            key(&mut t, KeyCode::Backspace);
        }
        keys(&mut t, "sub/g");
        assert_eq!(rows(&t), [" - sub", ">  guide.md"]);
        // Cancelling comes back to where it was.
        key(&mut t, KeyCode::Esc);
        assert!(t.prompt.is_none() && t.filter.is_none());
        assert_eq!(selected(&t), "sub");
        assert_eq!(t.rows().len(), 4);

        keys(&mut t, "/G");
        assert_eq!(rows(&t), [">Guide.md"]);
        key(&mut t, KeyCode::Backspace);
        keys(&mut t, "guide");
        // The arrows go through what's found, and Enter opens it.
        key(&mut t, KeyCode::Down);
        key(&mut t, KeyCode::Down);
        assert_eq!(
            key(&mut t, KeyCode::Enter),
            Act::Open("docs/sub/guide.md".into())
        );
        // The filter stays until Esc, which keeps the file selected.
        assert_eq!(t.rows().len(), 3);
        assert_eq!(key(&mut t, KeyCode::Esc), Act::Nothing);
        assert_eq!(selected(&t), "guide.md");
        assert_eq!(t.rows().len(), 6);

        keys(&mut t, "/nothing");
        assert!(t.rows().is_empty());
        assert_eq!(key(&mut t, KeyCode::Enter), Act::Nothing);
    }

    #[test]
    fn scrolls_to_what_is_selected() {
        let names: Vec<String> = (10..40).map(|i| format!("{i}.md")).collect();
        let names: Vec<&str> = names.iter().map(String::as_str).collect();
        let mut t = tree(&names);
        t.layout(10);
        keys(&mut t, " ");
        assert_eq!((t.cursor(), t.scroll), (10, 1));
        keys(&mut t, "G");
        assert_eq!((t.cursor(), t.scroll), (29, 20));
        // The wheel leaves the selection, and the next key comes back.
        t.scroll_by(-20);
        assert_eq!((t.cursor(), t.scroll), (29, 0));
        keys(&mut t, "k");
        assert_eq!((t.cursor(), t.scroll), (28, 19));
        // It stays on screen when the terminal gets smaller.
        t.layout(3);
        assert_eq!(t.scroll, 26);
        keys(&mut t, "g");
        assert_eq!((t.cursor(), t.scroll), (0, 0));
    }
}
